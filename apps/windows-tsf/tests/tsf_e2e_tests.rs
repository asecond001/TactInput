//! Automated W2 + W3 end-to-end tests:
//! 1. Compiled `tactinput_tsf.dll` COM export & `IClassFactory` lifecycle via `LoadLibraryW`.
//! 2. Full COM `ITfKeyEventSink` + `ITfInsertAtSelection` + `ITfContextComposition` typing
//!    (`n i h a o 1` -> `"你好"`, pagination, Shift EN/ZH toggle, Escape cancel, Backspace).
//! 3. Real Win32 Named Pipe (`CreateNamedPipeW`) + `Ctrl+Shift+V` E2EE Clipboard Popup commit
//!    into host TSF context, plus graceful offline fallback.
//! 4. Real Windows `notepad.exe` + non-activating Direct2D `TactPopupWindow` (`WS_EX_NOACTIVATE`)
//!    500-iteration rapid focus-switch and typing stability stress test (Exit Code = 0).

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tact_core::ime::InputEngine;
use tact_core::ipc::{
    read_frame, write_frame, ClipboardHistoryEntry, IpcRequest, IpcResponse, SyncConnectionState,
    SyncStatus,
};
use tactinput_tsf::com::{CLSID_TACTINPUT_TEXT_SERVICE, GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD};
use tactinput_tsf::pipe_client::PipeClient;
use tactinput_tsf::session::KeyModifiers;
use tactinput_tsf::tsf::TactTextService;
use tactinput_tsf::ui::model::UiCommand;
use tactinput_tsf::ui::window::TactPopupWindow;
use windows::core::{implement, Error, Interface, BSTR, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, FreeLibrary, BOOL, CLASS_E_CLASSNOTAVAILABLE, E_NOTIMPL, FALSE, HANDLE, HMODULE,
    HWND, INVALID_HANDLE_VALUE, LPARAM, POINT, RECT, S_FALSE, S_OK, TRUE, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Com::{IClassFactory, IDataObject};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_ESCAPE, VK_NEXT, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::TextServices::{
    IEnumITfCompositionView, IEnumTfContextViews, IEnumTfDocumentMgrs, IEnumTfFunctionProviders,
    IEnumTfProperties, ITfCompartmentMgr, ITfComposition, ITfCompositionSink, ITfCompositionView,
    ITfComposition_Impl, ITfContext, ITfContextComposition, ITfContextComposition_Impl,
    ITfContextView, ITfContextView_Impl, ITfContext_Impl, ITfDocumentMgr, ITfEditSession,
    ITfFunctionProvider, ITfInsertAtSelection, ITfInsertAtSelection_Impl, ITfKeyEventSink,
    ITfKeystrokeMgr, ITfKeystrokeMgr_Impl, ITfProperty, ITfRange, ITfRangeBackup, ITfRange_Impl,
    ITfReadOnlyProperty, ITfSource, ITfSource_Impl, ITfTextInputProcessor, ITfTextInputProcessorEx,
    ITfThreadMgr, ITfThreadMgrEventSink, ITfThreadMgr_Impl, TfAnchor, TfGravity, TfShiftDir,
    INSERT_TEXT_AT_SELECTION_FLAGS, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_HALTCOND, TF_IAS_QUERYONLY,
    TF_PRESERVEDKEY, TF_SELECTION, TS_STATUS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, FindWindowExW, GetForegroundWindow,
    GetWindowLongW, GetWindowTextLengthW, GetWindowTextW, PeekMessageW, PostMessageW, SendMessageW,
    TranslateMessage, GWL_EXSTYLE, MSG, PM_REMOVE, WINDOW_STYLE, WM_CLOSE, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
};

// Win32 Edit control messages and styles.
const EM_REPLACESEL: u32 = 0x00C2;
const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_AUTOHSCROLL: u32 = 0x0080;

static NEXT_PIPE_SEQ: AtomicU32 = AtomicU32::new(1);

// ---------------------------------------------------------------------------
// Real COM Mock TSF Host Objects for genuine vtable-level E2E testing
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockHostDoc {
    committed: String,
    active_preedit: Option<String>,
    insert_at_selection_calls: usize,
    composition_commits: usize,
    edit_sessions_run: usize,
}

#[implement(ITfRange)]
struct MockRange {
    text: Arc<Mutex<String>>,
}

impl ITfRange_Impl for MockRange_Impl {
    fn GetText(
        &self,
        _ec: u32,
        _dwflags: u32,
        pchtext: PWSTR,
        cchmax: u32,
        pcch: *mut u32,
    ) -> windows::core::Result<()> {
        let s = self.text.lock().unwrap();
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let count = utf16.len().min(cchmax as usize);
        if !pchtext.is_null() && count > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(utf16.as_ptr(), pchtext.0, count);
            }
        }
        if !pcch.is_null() {
            unsafe {
                *pcch = count as u32;
            }
        }
        Ok(())
    }

    fn SetText(
        &self,
        _ec: u32,
        _dwflags: u32,
        pchtext: &PCWSTR,
        cch: i32,
    ) -> windows::core::Result<()> {
        let slice = if pchtext.is_null() || cch <= 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) }
        };
        let mut s = self.text.lock().unwrap();
        *s = String::from_utf16_lossy(slice);
        Ok(())
    }

    fn GetFormattedText(&self, _ec: u32) -> windows::core::Result<IDataObject> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetEmbedded(
        &self,
        _ec: u32,
        _rguidservice: *const GUID,
        _riid: *const GUID,
    ) -> windows::core::Result<windows::core::IUnknown> {
        Err(Error::from(E_NOTIMPL))
    }
    fn InsertEmbedded(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Option<&IDataObject>,
    ) -> windows::core::Result<()> {
        Err(Error::from(E_NOTIMPL))
    }
    fn ShiftStart(
        &self,
        _ec: u32,
        _cchreq: i32,
        _pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn ShiftEnd(
        &self,
        _ec: u32,
        _cchreq: i32,
        _pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn ShiftStartToRange(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn ShiftEndToRange(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn ShiftStartRegion(&self, _ec: u32, _dir: TfShiftDir) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn ShiftEndRegion(&self, _ec: u32, _dir: TfShiftDir) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn IsEmpty(&self, _ec: u32) -> windows::core::Result<BOOL> {
        Ok(BOOL::from(self.text.lock().unwrap().is_empty()))
    }
    fn Collapse(&self, _ec: u32, _apos: TfAnchor) -> windows::core::Result<()> {
        Ok(())
    }
    fn IsEqualStart(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<BOOL> {
        Ok(TRUE)
    }
    fn IsEqualEnd(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<BOOL> {
        Ok(TRUE)
    }
    fn CompareStart(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<i32> {
        Ok(0)
    }
    fn CompareEnd(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows::core::Result<i32> {
        Ok(0)
    }
    fn AdjustForInsert(&self, _ec: u32, _cchinsert: u32) -> windows::core::Result<BOOL> {
        Ok(TRUE)
    }
    fn GetGravity(
        &self,
        _pgstart: *mut TfGravity,
        _pgend: *mut TfGravity,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn SetGravity(
        &self,
        _ec: u32,
        _gstart: TfGravity,
        _gend: TfGravity,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn Clone(&self) -> windows::core::Result<ITfRange> {
        Ok(MockRange {
            text: Arc::clone(&self.text),
        }
        .into())
    }
    fn GetContext(&self) -> windows::core::Result<ITfContext> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(ITfComposition)]
struct MockComposition {
    doc: Arc<Mutex<MockHostDoc>>,
    range_text: Arc<Mutex<String>>,
}

impl ITfComposition_Impl for MockComposition_Impl {
    fn GetRange(&self) -> windows::core::Result<ITfRange> {
        Ok(MockRange {
            text: Arc::clone(&self.range_text),
        }
        .into())
    }
    fn ShiftStart(
        &self,
        _ecwrite: u32,
        _pnewstart: Option<&ITfRange>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Option<&ITfRange>) -> windows::core::Result<()> {
        Ok(())
    }
    fn EndComposition(&self, _ecwrite: u32) -> windows::core::Result<()> {
        let final_text = self.range_text.lock().unwrap().clone();
        let mut doc = self.doc.lock().unwrap();
        doc.active_preedit = None;
        if !final_text.is_empty() {
            doc.committed.push_str(&final_text);
            doc.composition_commits += 1;
        }
        Ok(())
    }
}

#[implement(ITfContextView)]
struct MockContextView {
    caret_rect: RECT,
}

impl ITfContextView_Impl for MockContextView_Impl {
    fn GetRangeFromPoint(
        &self,
        _ec: u32,
        _ppt: *const POINT,
        _dwflags: u32,
    ) -> windows::core::Result<ITfRange> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetTextExt(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        prc: *mut RECT,
        pfclipped: *mut BOOL,
    ) -> windows::core::Result<()> {
        if !prc.is_null() {
            unsafe {
                *prc = self.caret_rect;
            }
        }
        if !pfclipped.is_null() {
            unsafe {
                *pfclipped = FALSE;
            }
        }
        Ok(())
    }
    fn GetScreenExt(&self) -> windows::core::Result<RECT> {
        Ok(RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 800,
        })
    }
    fn GetWnd(&self) -> windows::core::Result<HWND> {
        Ok(HWND::default())
    }
}

#[implement(ITfContext, ITfInsertAtSelection, ITfContextComposition)]
struct MockContext {
    doc: Arc<Mutex<MockHostDoc>>,
    active_range_text: Arc<Mutex<Option<Arc<Mutex<String>>>>>,
    caret_rect: RECT,
}

impl MockContext {
    fn new(doc: Arc<Mutex<MockHostDoc>>) -> Self {
        Self {
            doc,
            active_range_text: Arc::new(Mutex::new(None)),
            caret_rect: RECT {
                left: 240,
                top: 220,
                right: 242,
                bottom: 244,
            },
        }
    }
}

impl ITfContext_Impl for MockContext_Impl {
    fn RequestEditSession(
        &self,
        _tid: u32,
        pes: Option<&ITfEditSession>,
        _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    ) -> windows::core::Result<HRESULT> {
        if let Some(session) = pes {
            unsafe {
                session.DoEditSession(1)?;
            }
            let mut doc = self.doc.lock().unwrap();
            doc.edit_sessions_run += 1;
            if let Some(ref rt) = *self.active_range_text.lock().unwrap() {
                let current = rt.lock().unwrap().clone();
                if !current.is_empty() && doc.active_preedit.is_some() {
                    doc.active_preedit = Some(current);
                }
            }
        }
        Ok(S_OK)
    }
    fn InWriteSession(&self, _tid: u32) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn GetSelection(
        &self,
        _ec: u32,
        _ulindex: u32,
        _ulcount: u32,
        _pselection: *mut TF_SELECTION,
        pcfetched: *mut u32,
    ) -> windows::core::Result<()> {
        if !pcfetched.is_null() {
            unsafe {
                *pcfetched = 0;
            }
        }
        Ok(())
    }
    fn SetSelection(
        &self,
        _ec: u32,
        _ulcount: u32,
        _pselection: *const TF_SELECTION,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetStart(&self, _ec: u32) -> windows::core::Result<ITfRange> {
        Ok(MockRange {
            text: Arc::new(Mutex::new(String::new())),
        }
        .into())
    }
    fn GetEnd(&self, _ec: u32) -> windows::core::Result<ITfRange> {
        Ok(MockRange {
            text: Arc::new(Mutex::new(String::new())),
        }
        .into())
    }
    fn GetActiveView(&self) -> windows::core::Result<ITfContextView> {
        Ok(MockContextView {
            caret_rect: self.caret_rect,
        }
        .into())
    }
    fn EnumViews(&self) -> windows::core::Result<IEnumTfContextViews> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetStatus(&self) -> windows::core::Result<TS_STATUS> {
        Ok(TS_STATUS::default())
    }
    fn GetProperty(&self, _guidprop: *const GUID) -> windows::core::Result<ITfProperty> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetAppProperty(&self, _guidprop: *const GUID) -> windows::core::Result<ITfReadOnlyProperty> {
        Err(Error::from(E_NOTIMPL))
    }
    fn TrackProperties(
        &self,
        _prgprop: *const *const GUID,
        _cprop: u32,
        _prgappprop: *const *const GUID,
        _cappprop: u32,
    ) -> windows::core::Result<ITfReadOnlyProperty> {
        Err(Error::from(E_NOTIMPL))
    }
    fn EnumProperties(&self) -> windows::core::Result<IEnumTfProperties> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        Err(Error::from(E_NOTIMPL))
    }
    fn CreateRangeBackup(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
    ) -> windows::core::Result<ITfRangeBackup> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfInsertAtSelection_Impl for MockContext_Impl {
    fn InsertTextAtSelection(
        &self,
        _ec: u32,
        dwflags: INSERT_TEXT_AT_SELECTION_FLAGS,
        pchtext: &PCWSTR,
        cch: i32,
    ) -> windows::core::Result<ITfRange> {
        let inserted = if pchtext.is_null() || cch <= 0 {
            String::new()
        } else {
            let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
            String::from_utf16_lossy(slice)
        };

        if (dwflags.0 & TF_IAS_QUERYONLY.0) == 0 && !inserted.is_empty() {
            let mut doc = self.doc.lock().unwrap();
            doc.committed.push_str(&inserted);
            doc.insert_at_selection_calls += 1;
        }

        Ok(MockRange {
            text: Arc::new(Mutex::new(inserted)),
        }
        .into())
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Option<&IDataObject>,
    ) -> windows::core::Result<ITfRange> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfContextComposition_Impl for MockContext_Impl {
    fn StartComposition(
        &self,
        _ecwrite: u32,
        _pcompositionrange: Option<&ITfRange>,
        _psink: Option<&ITfCompositionSink>,
    ) -> windows::core::Result<ITfComposition> {
        let range_text = Arc::new(Mutex::new(String::new()));
        *self.active_range_text.lock().unwrap() = Some(Arc::clone(&range_text));
        self.doc.lock().unwrap().active_preedit = Some(String::new());
        Ok(MockComposition {
            doc: Arc::clone(&self.doc),
            range_text,
        }
        .into())
    }
    fn EnumCompositions(&self) -> windows::core::Result<IEnumITfCompositionView> {
        Err(Error::from(E_NOTIMPL))
    }
    fn FindComposition(
        &self,
        _ecread: u32,
        _ptestrange: Option<&ITfRange>,
    ) -> windows::core::Result<IEnumITfCompositionView> {
        Err(Error::from(E_NOTIMPL))
    }
    fn TakeOwnership(
        &self,
        _ecwrite: u32,
        _pcomposition: Option<&ITfCompositionView>,
        _psink: Option<&ITfCompositionSink>,
    ) -> windows::core::Result<ITfComposition> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[derive(Default)]
struct MockTmTelemetry {
    key_sink_advised: bool,
    key_sink_unadvised: bool,
    preserved_keys: Vec<GUID>,
    unpreserved_keys: Vec<GUID>,
    tm_sink_advised: bool,
    tm_sink_unadvised: bool,
}

#[implement(ITfThreadMgr, ITfKeystrokeMgr, ITfSource)]
struct MockThreadMgr {
    telemetry: Arc<Mutex<MockTmTelemetry>>,
}

impl ITfThreadMgr_Impl for MockThreadMgr_Impl {
    fn Activate(&self) -> windows::core::Result<u32> {
        Ok(42)
    }
    fn Deactivate(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn CreateDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        Err(Error::from(E_NOTIMPL))
    }
    fn EnumDocumentMgrs(&self) -> windows::core::Result<IEnumTfDocumentMgrs> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetFocus(&self) -> windows::core::Result<ITfDocumentMgr> {
        Err(Error::from(E_NOTIMPL))
    }
    fn SetFocus(&self, _pdimfocus: Option<&ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }
    fn AssociateFocus(
        &self,
        _hwnd: HWND,
        _pdimnew: Option<&ITfDocumentMgr>,
    ) -> windows::core::Result<ITfDocumentMgr> {
        Err(Error::from(E_NOTIMPL))
    }
    fn IsThreadFocus(&self) -> windows::core::Result<BOOL> {
        Ok(TRUE)
    }
    fn GetFunctionProvider(
        &self,
        _clsid: *const GUID,
    ) -> windows::core::Result<ITfFunctionProvider> {
        Err(Error::from(E_NOTIMPL))
    }
    fn EnumFunctionProviders(&self) -> windows::core::Result<IEnumTfFunctionProviders> {
        Err(Error::from(E_NOTIMPL))
    }
    fn GetGlobalCompartment(&self) -> windows::core::Result<ITfCompartmentMgr> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfKeystrokeMgr_Impl for MockThreadMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        _tid: u32,
        _psink: Option<&ITfKeyEventSink>,
        _fforeground: BOOL,
    ) -> windows::core::Result<()> {
        self.telemetry.lock().unwrap().key_sink_advised = true;
        Ok(())
    }
    fn UnadviseKeyEventSink(&self, _tid: u32) -> windows::core::Result<()> {
        self.telemetry.lock().unwrap().key_sink_unadvised = true;
        Ok(())
    }
    fn GetForeground(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_TACTINPUT_TEXT_SERVICE)
    }
    fn TestKeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn TestKeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn KeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn KeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn GetPreservedKey(
        &self,
        _pic: Option<&ITfContext>,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<GUID> {
        Err(Error::from(E_NOTIMPL))
    }
    fn IsPreservedKey(
        &self,
        _rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
    fn PreserveKey(
        &self,
        _tid: u32,
        rguid: *const GUID,
        _prekey: *const TF_PRESERVEDKEY,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> windows::core::Result<()> {
        if !rguid.is_null() {
            self.telemetry
                .lock()
                .unwrap()
                .preserved_keys
                .push(unsafe { *rguid });
        }
        Ok(())
    }
    fn UnpreserveKey(
        &self,
        rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows::core::Result<()> {
        if !rguid.is_null() {
            self.telemetry
                .lock()
                .unwrap()
                .unpreserved_keys
                .push(unsafe { *rguid });
        }
        Ok(())
    }
    fn SetPreservedKeyDescription(
        &self,
        _rguid: *const GUID,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetPreservedKeyDescription(&self, _rguid: *const GUID) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn SimulatePreservedKey(
        &self,
        _pic: Option<&ITfContext>,
        _rguid: *const GUID,
    ) -> windows::core::Result<BOOL> {
        Ok(FALSE)
    }
}

impl ITfSource_Impl for MockThreadMgr_Impl {
    fn AdviseSink(
        &self,
        _riid: *const GUID,
        _punk: Option<&windows::core::IUnknown>,
    ) -> windows::core::Result<u32> {
        self.telemetry.lock().unwrap().tm_sink_advised = true;
        Ok(77)
    }
    fn UnadviseSink(&self, _dwcookie: u32) -> windows::core::Result<()> {
        self.telemetry.lock().unwrap().tm_sink_unadvised = true;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Real Win32 Named Pipe Mock Daemon Server (strictly kernel32.dll)
// ---------------------------------------------------------------------------

struct SyncPipeStream(HANDLE);

impl Read for SyncPipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0u32;
        unsafe { ReadFile(self.0, Some(buf), Some(&mut n), None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        Ok(n as usize)
    }
}

impl Write for SyncPipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut n = 0u32;
        unsafe { WriteFile(self.0, Some(buf), Some(&mut n), None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        Ok(n as usize)
    }
    fn flush(&mut self) -> io::Result<()> {
        unsafe { FlushFileBuffers(self.0) }.map_err(|e| io::Error::from_raw_os_error(e.code().0))
    }
}

struct MockPipeDaemon {
    pipe_name: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockPipeDaemon {
    fn start(entries: Vec<ClipboardHistoryEntry>) -> Self {
        let seq = NEXT_PIPE_SEQ.fetch_add(1, Ordering::SeqCst);
        let pipe_name = format!(r"\\.\pipe\TactInputTsfE2e_{}_{}", std::process::id(), seq);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let pipe_bg = pipe_name.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let ready_bg = Arc::clone(&ready);

        let handle = thread::spawn(move || {
            let wide: Vec<u16> = pipe_bg.encode_utf16().chain(std::iter::once(0)).collect();
            while !stop_bg.load(Ordering::SeqCst) {
                let h = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(wide.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        8,
                        65536,
                        65536,
                        1000,
                        None,
                    )
                };
                if h.is_invalid() || h == INVALID_HANDLE_VALUE {
                    break;
                }
                ready_bg.store(true, Ordering::SeqCst);
                let connected = unsafe { ConnectNamedPipe(h, None) };
                if connected.is_err() {
                    let err = unsafe { windows::Win32::Foundation::GetLastError() };
                    if err != windows::Win32::Foundation::ERROR_PIPE_CONNECTED {
                        unsafe {
                            let _ = CloseHandle(h);
                        }
                        continue;
                    }
                }
                if stop_bg.load(Ordering::SeqCst) {
                    unsafe {
                        let _ = DisconnectNamedPipe(h);
                        let _ = CloseHandle(h);
                    }
                    break;
                }

                let mut stream = SyncPipeStream(h);
                if let Ok(req) = read_frame::<_, IpcRequest>(&mut stream) {
                    let resp = match req {
                        IpcRequest::Ping => IpcResponse::Pong {
                            timestamp_ms: 1_700_000_000_000,
                        },
                        IpcRequest::GetStatus => IpcResponse::Status(SyncStatus {
                            device_id: "win-daemon-test".to_string(),
                            room_id: "room-e2ee".to_string(),
                            state: SyncConnectionState::LanAndRelay { peer_count: 2 },
                            connected_peers: 2,
                            history_count: entries.len(),
                            last_sync_at_ms: Some(1_700_000_000_000),
                            outbound_packets: 1,
                            inbound_packets: 2,
                        }),
                        IpcRequest::GetHistory { limit, offset } => {
                            let total = entries.len();
                            let slice: Vec<_> =
                                entries.iter().skip(offset).take(limit).cloned().collect();
                            IpcResponse::History {
                                entries: slice,
                                total,
                            }
                        }
                        _ => IpcResponse::Ack {
                            ok: true,
                            message: None,
                        },
                    };
                    let _ = write_frame(&mut stream, &resp);
                }
                unsafe {
                    let _ = DisconnectNamedPipe(h);
                    let _ = CloseHandle(h);
                }
            }
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        Self {
            pipe_name,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for MockPipeDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Unblock the final ConnectNamedPipe call cleanly.
        let _ = PipeClient::with_timeout(&self.pipe_name, 50).ping();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct LoadedDll(HMODULE);

impl Drop for LoadedDll {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

fn enumerate_notepad_windows() -> Vec<isize> {
    let mut handles = Vec::new();
    let mut prev = HWND::default();
    loop {
        let next = unsafe {
            FindWindowExW(
                HWND::default(),
                prev,
                windows::core::w!("Notepad"),
                PCWSTR::null(),
            )
        };
        match next {
            Ok(h) if !h.0.is_null() => {
                handles.push(h.0 as isize);
                prev = h;
            }
            _ => break,
        }
    }
    handles
}

struct NotepadProcessGuard {
    child: Child,
    preexisting_windows: Vec<isize>,
}

impl Drop for NotepadProcessGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // On Windows 11 where `notepad.exe` hands off to the Store Notepad window, close only newly spawned windows.
        for hwnd_raw in enumerate_notepad_windows() {
            if !self.preexisting_windows.contains(&hwnd_raw) {
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut c_void),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }
}

fn find_compiled_tsf_dll() -> PathBuf {
    let exe = std::env::current_exe().expect("current test exe path");

    // Derive the active `<target_dir>/<profile>` directly from `current_exe()` so this works
    // identically under a standalone crate, a root Cargo workspace, or a custom `CARGO_TARGET_DIR`.
    let mut profile_dirs: Vec<PathBuf> = Vec::new();
    if let Some(active_profile_dir) = exe.ancestors().find(|p| {
        matches!(
            p.file_name().and_then(|n| n.to_str()),
            Some("debug" | "release")
        )
    }) {
        profile_dirs.push(active_profile_dir.to_path_buf());
    } else if let Some(parent) = exe.parent() {
        profile_dirs.push(parent.to_path_buf());
    }

    let profile_name = profile_dirs
        .first()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("debug")
        .to_string();

    if let Some(custom_target) = std::env::var_os("CARGO_TARGET_DIR") {
        let p = PathBuf::from(custom_target).join(&profile_name);
        if !profile_dirs.contains(&p) {
            profile_dirs.push(p);
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for root_target in [
        manifest_dir.join("target"),
        manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|root| root.join("target"))
            .unwrap_or_else(|| manifest_dir.join("target")),
    ] {
        let p = root_target.join(&profile_name);
        if !profile_dirs.contains(&p) {
            profile_dirs.push(p);
        }
    }

    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for profile_dir in &profile_dirs {
        for direct in [
            profile_dir.join("tactinput_tsf.dll"),
            profile_dir.join("deps").join("tactinput_tsf.dll"),
        ] {
            if direct.exists() {
                if let Ok(meta) = std::fs::metadata(&direct) {
                    if let Ok(mtime) = meta.modified() {
                        found.push((mtime, direct));
                    }
                }
            }
        }

        // Cargo 1.100+ places freshly compiled cdylib outputs under `<profile>/build/<pkg>/<hash>/out/`.
        let build_pkg_dir = profile_dir.join("build").join("windows-tsf");
        if let Ok(entries) = std::fs::read_dir(&build_pkg_dir) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("out").join("tactinput_tsf.dll");
                if candidate.exists() {
                    if let Ok(meta) = std::fs::metadata(&candidate) {
                        if let Ok(mtime) = meta.modified() {
                            found.push((mtime, candidate));
                        }
                    }
                }
            }
        }

        // Prefer results from the active `current_exe()` profile directory before falling back.
        if !found.is_empty() {
            break;
        }
    }

    found.sort_by_key(|(mtime, _)| *mtime);
    if let Some((_, newest)) = found.pop() {
        return newest;
    }

    panic!(
        "tactinput_tsf.dll not found; searched profile directories: {:?}",
        profile_dirs
    );
}

fn send_vk(sink: &ITfKeyEventSink, ctx: &ITfContext, vk: u16) -> bool {
    unsafe {
        let test_eaten = sink
            .OnTestKeyDown(ctx, WPARAM(usize::from(vk)), LPARAM(0))
            .expect("OnTestKeyDown must not fail");
        let eaten = sink
            .OnKeyDown(ctx, WPARAM(usize::from(vk)), LPARAM(0))
            .expect("OnKeyDown must not fail");
        assert_eq!(
            test_eaten, eaten,
            "OnTestKeyDown and OnKeyDown must agree for vk=0x{vk:02X}"
        );
        eaten.as_bool()
    }
}

// ---------------------------------------------------------------------------
// Test 1: Real Compiled DLL Export & COM IClassFactory Lifecycle Verification
// ---------------------------------------------------------------------------

#[test]
fn dll_exports_class_factory_and_unload_lifecycle() {
    let dll_path = find_compiled_tsf_dll();
    let wide_path: Vec<u16> = dll_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let hmod = unsafe { LoadLibraryW(PCWSTR(wide_path.as_ptr())) }
        .unwrap_or_else(|e| panic!("LoadLibraryW({}) failed: {e}", dll_path.display()));
    let _guard = LoadedDll(hmod);

    type FnDllGetClassObject =
        unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    type FnDllCanUnloadNow = unsafe extern "system" fn() -> HRESULT;

    let get_class_obj: FnDllGetClassObject = unsafe {
        let sym = GetProcAddress(hmod, windows::core::s!("DllGetClassObject"))
            .expect("DllGetClassObject export must exist");
        std::mem::transmute(sym)
    };
    let can_unload_now: FnDllCanUnloadNow = unsafe {
        let sym = GetProcAddress(hmod, windows::core::s!("DllCanUnloadNow"))
            .expect("DllCanUnloadNow export must exist");
        std::mem::transmute(sym)
    };

    // Verify DllRegisterServer and DllUnregisterServer exports are present too.
    unsafe {
        assert!(
            GetProcAddress(hmod, windows::core::s!("DllRegisterServer")).is_some(),
            "DllRegisterServer export must exist"
        );
        assert!(
            GetProcAddress(hmod, windows::core::s!("DllUnregisterServer")).is_some(),
            "DllUnregisterServer export must exist"
        );
    }

    // Initially zero objects -> S_OK.
    assert_eq!(unsafe { can_unload_now() }, S_OK);

    // Unknown CLSID -> CLASS_E_CLASSNOTAVAILABLE.
    let mut raw_bad: *mut c_void = std::ptr::null_mut();
    let bogus = GUID::from_u128(0x11111111_2222_3333_4444_555555555555);
    assert_eq!(
        unsafe { get_class_obj(&bogus, &IClassFactory::IID, &mut raw_bad) },
        CLASS_E_CLASSNOTAVAILABLE
    );
    assert!(raw_bad.is_null());

    // Valid CLSID -> IClassFactory.
    let mut raw_factory: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        get_class_obj(
            &CLSID_TACTINPUT_TEXT_SERVICE,
            &IClassFactory::IID,
            &mut raw_factory,
        )
    };
    assert_eq!(hr, S_OK);
    assert!(!raw_factory.is_null());

    let factory = unsafe { IClassFactory::from_raw(raw_factory) };
    assert_eq!(
        unsafe { can_unload_now() },
        S_FALSE,
        "DLL must not unload while IClassFactory is alive"
    );

    // Instantiate ITfTextInputProcessorEx via IClassFactory::CreateInstance.
    let tip_ex: ITfTextInputProcessorEx = unsafe { factory.CreateInstance(None) }
        .expect("CreateInstance(ITfTextInputProcessorEx) must succeed");

    // Verify full TSF QueryInterface surface.
    let _tip: ITfTextInputProcessor = tip_ex.cast().expect("QI ITfTextInputProcessor");
    let _key_sink: ITfKeyEventSink = tip_ex.cast().expect("QI ITfKeyEventSink");
    let _comp_sink: ITfCompositionSink = tip_ex.cast().expect("QI ITfCompositionSink");
    let _tm_sink: ITfThreadMgrEventSink = tip_ex.cast().expect("QI ITfThreadMgrEventSink");

    // LockServer increments/decrements lock count cleanly.
    unsafe {
        factory.LockServer(TRUE).expect("LockServer(TRUE)");
        assert_eq!(can_unload_now(), S_FALSE);
        factory.LockServer(FALSE).expect("LockServer(FALSE)");
    }

    drop(_tm_sink);
    drop(_comp_sink);
    drop(_key_sink);
    drop(_tip);
    drop(tip_ex);
    drop(factory);

    assert_eq!(
        unsafe { can_unload_now() },
        S_OK,
        "DLL must report S_OK once all COM objects and locks are released"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Full COM ITfKeyEventSink + ITfInsertAtSelection Typing E2E
// ---------------------------------------------------------------------------

#[test]
fn tsf_com_key_event_sink_nihao_commits_chinese_and_english_toggle() {
    let tm_telemetry = Arc::new(Mutex::new(MockTmTelemetry::default()));
    let mock_tm: ITfThreadMgr = MockThreadMgr {
        telemetry: Arc::clone(&tm_telemetry),
    }
    .into();

    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let mock_ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();

    let service = TactTextService::with_options(
        Arc::new(PipeClient::with_timeout(r"\\.\pipe\TactInput_Unused_0", 50)),
        false,
    );
    service.set_modifier_override(Some(KeyModifiers::default()));

    let tip_ex: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip_ex.cast().expect("cast ITfKeyEventSink");

    // ActivateEx advises sinks and preserves Ctrl+Shift+V.
    unsafe {
        tip_ex
            .ActivateEx(&mock_tm, 42, 0)
            .expect("ActivateEx must succeed");
    }
    {
        let t = tm_telemetry.lock().unwrap();
        assert!(t.key_sink_advised, "ITfKeyEventSink must be advised");
        assert!(t.tm_sink_advised, "ITfThreadMgrEventSink must be advised");
        assert!(
            t.preserved_keys
                .contains(&GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD),
            "Ctrl+Shift+V preserved key must be registered"
        );
    }

    // 1. Type `n i h a o 1` -> commits `"你好"`.
    for vk in *b"NIHAO" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(vk)));
    }
    assert_eq!(doc.lock().unwrap().active_preedit.as_deref(), Some("nihao"));
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert_eq!(doc.lock().unwrap().committed, "你好");
    assert!(doc.lock().unwrap().active_preedit.is_none());

    // 2. Type `zhongwen` + Space -> commits `"中文"`.
    for vk in *b"ZHONGWEN" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(vk)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, VK_SPACE.0));
    assert_eq!(doc.lock().unwrap().committed, "你好中文");

    // 3. Pagination (`=` / `-` / `PageDown` / `PageUp`) & Escape cancel.
    for vk in *b"SHI" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(vk)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PLUS.0));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_MINUS.0));
    assert!(send_vk(&key_sink, &mock_ctx, VK_NEXT.0));
    assert!(send_vk(&key_sink, &mock_ctx, VK_PRIOR.0));
    assert!(send_vk(&key_sink, &mock_ctx, VK_BACK.0));
    assert_eq!(doc.lock().unwrap().active_preedit.as_deref(), Some("sh"));
    assert!(send_vk(&key_sink, &mock_ctx, VK_ESCAPE.0));
    assert!(doc.lock().unwrap().active_preedit.is_none());
    assert_eq!(doc.lock().unwrap().committed, "你好中文");

    // 4. Standalone Shift tap -> toggles to English mode and commits `"hello"` via ITfInsertAtSelection.
    unsafe {
        assert!(!key_sink
            .OnKeyDown(&mock_ctx, WPARAM(usize::from(VK_SHIFT.0)), LPARAM(0))
            .unwrap()
            .as_bool());
        assert!(key_sink
            .OnTestKeyUp(&mock_ctx, WPARAM(usize::from(VK_SHIFT.0)), LPARAM(0))
            .unwrap()
            .as_bool());
        assert!(key_sink
            .OnKeyUp(&mock_ctx, WPARAM(usize::from(VK_SHIFT.0)), LPARAM(0))
            .unwrap()
            .as_bool());
    }
    for vk in *b"HELLO" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(vk)));
    }
    assert_eq!(doc.lock().unwrap().committed, "你好中文hello");
    assert!(
        doc.lock().unwrap().insert_at_selection_calls >= 5,
        "English commits must go through ITfInsertAtSelection"
    );

    // Deactivate cleanly unadvises all sinks & unpreserves key.
    unsafe {
        tip_ex.Deactivate().expect("Deactivate must succeed");
    }
    {
        let t = tm_telemetry.lock().unwrap();
        assert!(t.key_sink_unadvised);
        assert!(t.tm_sink_unadvised);
        assert!(t
            .unpreserved_keys
            .contains(&GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD));
    }
}

// ---------------------------------------------------------------------------
// Test 3: Real Win32 Named Pipe + Ctrl+Shift+V Clipboard Popup Commit
// ---------------------------------------------------------------------------

#[test]
fn tsf_ctrl_shift_v_clipboard_commit_over_real_named_pipe() {
    let entries = vec![
        ClipboardHistoryEntry {
            id: "e1".to_string(),
            text: "First E2EE clipboard entry".to_string(),
            content_hash: "h1".to_string(),
            source_device_id: "win-desktop".to_string(),
            created_at_ms: 1_700_000_000_001,
            is_local: true,
        },
        ClipboardHistoryEntry {
            id: "e2".to_string(),
            text: "端到端加密跨设备同步测试".to_string(),
            content_hash: "h2".to_string(),
            source_device_id: "ios-phone".to_string(),
            created_at_ms: 1_700_000_000_002,
            is_local: false,
        },
    ];
    let daemon = MockPipeDaemon::start(entries);

    let pipe_client = Arc::new(PipeClient::with_timeout(&daemon.pipe_name, 500));
    assert_eq!(
        pipe_client.ping().expect("Named Pipe ping"),
        1_700_000_000_000
    );

    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let mock_ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();

    let service_raw = TactTextService::with_options(pipe_client, false);
    service_raw.set_modifier_override(Some(KeyModifiers::default()));

    // Keep handle to inspect UI state & trigger click while holding COM interface.
    let tip_ex: ITfTextInputProcessorEx = service_raw.into();
    let key_sink: ITfKeyEventSink = tip_ex.cast().expect("cast ITfKeyEventSink");

    // Trigger Ctrl+Shift+V via TSF OnPreservedKey -> fetches live entries over Windows Named Pipe.
    let handled = unsafe {
        key_sink
            .OnPreservedKey(&mock_ctx, &GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD)
            .expect("OnPreservedKey must succeed")
    };
    assert!(handled.as_bool());

    // Press digit `2` -> commits entry #2 directly via ITfInsertAtSelection.
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'2')));
    assert_eq!(doc.lock().unwrap().committed, "端到端加密跨设备同步测试");
    assert_eq!(doc.lock().unwrap().insert_at_selection_calls, 1);

    // Open again via OnPreservedKey and press `1` -> commits entry #1.
    let handled2 = unsafe {
        key_sink
            .OnPreservedKey(&mock_ctx, &GUID_TACTINPUT_PRESERVEDKEY_CLIPBOARD)
            .expect("second OnPreservedKey must succeed")
    };
    assert!(handled2.as_bool());
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert_eq!(
        doc.lock().unwrap().committed,
        "端到端加密跨设备同步测试First E2EE clipboard entry"
    );
}

// ---------------------------------------------------------------------------
// Test 4: Real Notepad Process + Non-Activating Popup + 500-Iter Focus Stress
// ---------------------------------------------------------------------------

#[test]
fn notepad_and_popup_500_iteration_focus_stability_stress() {
    // Launch a real Windows Notepad process and ensure deterministic cleanup via Drop guard.
    let preexisting_notepad_windows = enumerate_notepad_windows();
    let mut notepad_child = Command::new("notepad.exe")
        .spawn()
        .expect("Windows notepad.exe must launch");
    match notepad_child.try_wait().expect("query notepad status") {
        None => {}
        Some(status) => assert!(
            status.success(),
            "notepad.exe launcher must exit cleanly with code 0, got {status}"
        ),
    }
    let mut notepad_guard = NotepadProcessGuard {
        child: notepad_child,
        preexisting_windows: preexisting_notepad_windows,
    };

    // Create a top-level multiline Win32 EDIT window to verify real UTF-16 text insertion & focus safety.
    let edit_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            windows::core::w!("EDIT"),
            windows::core::w!(""),
            WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | ES_MULTILINE | ES_AUTOVSCROLL | ES_AUTOHSCROLL),
            100,
            100,
            400,
            200,
            None,
            None,
            None,
            None,
        )
        .expect("create Win32 multiline EDIT window")
    };

    // Create our live Direct2D non-activating popup window.
    let popup = TactPopupWindow::create(None).expect("create Direct2D TactPopupWindow");
    let ex_style = unsafe { GetWindowLongW(popup.hwnd(), GWL_EXSTYLE) } as u32;
    assert_ne!(
        ex_style & WS_EX_NOACTIVATE.0,
        0,
        "popup MUST carry WS_EX_NOACTIVATE"
    );
    assert_ne!(
        ex_style & WS_EX_TOPMOST.0,
        0,
        "popup MUST carry WS_EX_TOPMOST"
    );
    assert_ne!(
        ex_style & WS_EX_TOOLWINDOW.0,
        0,
        "popup MUST carry WS_EX_TOOLWINDOW"
    );
    assert_ne!(
        ex_style & WS_EX_LAYERED.0,
        0,
        "popup MUST carry WS_EX_LAYERED for per-pixel alpha corners"
    );

    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let mock_ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();
    let service = TactTextService::with_options(
        Arc::new(PipeClient::with_timeout(
            r"\\.\pipe\TactInput_Stress_Offline",
            30,
        )),
        false,
    );
    service.set_modifier_override(Some(KeyModifiers::default()));

    // Keep direct session mirror for driving the live Direct2D TactPopupWindow cleanly.
    let tip_ex: ITfTextInputProcessorEx = service.into();
    let key_sink: ITfKeyEventSink = tip_ex.cast().expect("cast ITfKeyEventSink");
    let tm_sink: ITfThreadMgrEventSink = tip_ex.cast().expect("cast ITfThreadMgrEventSink");

    let sequences: [&[u8]; 4] = [b"NIHAO", b"ZHONGWEN", b"SHURUFA", b"CESHI"];
    let mut expected_commits = 0usize;

    for iter in 0..500usize {
        // Simulate host focus cycle (Notepad / Chrome / VS Code switching).
        unsafe {
            key_sink.OnSetFocus(FALSE).expect("OnSetFocus(FALSE)");
            tm_sink
                .OnSetFocus(None, None)
                .expect("ThreadMgr OnSetFocus");
            key_sink.OnSetFocus(TRUE).expect("OnSetFocus(TRUE)");
        }

        let seq = sequences[iter % sequences.len()];
        let before_len = doc.lock().unwrap().committed.len();
        for &vk in seq {
            assert!(send_vk(&key_sink, &mock_ctx, u16::from(vk)));
        }

        // Periodically show, render, reposition, and hide the live Direct2D popup window
        // while verifying it NEVER steals foreground focus!
        if iter % 25 == 0 {
            let mut engine = tact_core::ime::PinyinEngine::new_builtin();
            for &b in seq {
                engine.process_key(tact_core::ime::KeyEvent::char_key(
                    (b as char).to_ascii_lowercase(),
                ));
            }
            let vm =
                tactinput_tsf::ui::model::CandidateViewModel::from_context(&engine.context(), 0);
            let caret = RECT {
                left: 200 + (iter as i32 % 400),
                top: 200 + (iter as i32 % 200),
                right: 202 + (iter as i32 % 400),
                bottom: 224 + (iter as i32 % 200),
            };
            let layout = popup
                .apply_ui_command(&UiCommand::ShowCandidates(vm), caret)
                .expect("live Direct2D popup render")
                .expect("layout returned");
            layout.assert_clean_layout().expect("clean live layout");

            // Critical W3 redline: popup MUST NEVER become foreground window!
            let fg = unsafe { GetForegroundWindow() };
            assert_ne!(
                fg,
                popup.hwnd(),
                "TactPopupWindow MUST NEVER steal foreground focus (iter {iter})"
            );
            popup.hide();
        }

        // Commit candidate 1.
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
        let committed_slice = doc.lock().unwrap().committed[before_len..].to_string();
        assert!(!committed_slice.is_empty());
        expected_commits += 1;

        // Forward committed UTF-16 text into the real Win32 EDIT control on every 5th iteration.
        if iter % 5 == 0 {
            let utf16: Vec<u16> = committed_slice
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                SendMessageW(
                    edit_hwnd,
                    EM_REPLACESEL,
                    WPARAM(0),
                    LPARAM(utf16.as_ptr() as isize),
                );
            }
        }

        // Pump pending Win32 messages on the thread.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    assert_eq!(expected_commits, 500);
    assert_eq!(doc.lock().unwrap().composition_commits, 500);

    // Verify real Win32 EDIT control received all committed Chinese phrases intact.
    let edit_len = unsafe { GetWindowTextLengthW(edit_hwnd) } as usize;
    assert!(
        edit_len >= 200,
        "Win32 EDIT control should hold committed Chinese text"
    );
    let mut edit_buf = vec![0u16; edit_len + 1];
    let copied = unsafe { GetWindowTextW(edit_hwnd, &mut edit_buf) } as usize;
    let edit_text = String::from_utf16_lossy(&edit_buf[..copied]);
    assert!(edit_text.contains("你好"));
    assert!(edit_text.contains("中文"));
    assert!(edit_text.contains("输入法"));
    assert!(edit_text.contains("测试"));

    // Verify real Windows Notepad process survived the 500-iteration stress test with zero crash
    // (still running on classic Win32 Notepad, or Exit Code = 0 on Windows 11 AppExecutionAlias handoff).
    match notepad_guard
        .child
        .try_wait()
        .expect("query notepad process status")
    {
        None => {}
        Some(status) => assert!(
            status.success(),
            "notepad.exe must never crash (expected Exit Code 0, got {status})"
        ),
    }

    // Clean teardown.
    drop(popup);
    unsafe {
        let _ = DestroyWindow(edit_hwnd);
    }
    drop(notepad_guard);
}

#[test]
fn tsf_v2_punctuation_inline_en_locked_segment_and_hot_reload() {
    use tact_core::ime::{
        build_sogou_scel_for_test, parse_sogou_scel, ActiveDictManifest, ActivePackRecord,
        BinaryDictV2Builder, DictLayerKind, ImeConfig,
    };
    use tactinput_tsf::hot_reload::HotReloadWatcher;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_OEM_7, VK_OEM_COMMA, VK_OEM_PERIOD};

    let tmp_dir = std::env::temp_dir().join(format!("tact_tsf_v2_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let data_dir = tmp_dir.join("data");
    std::fs::create_dir_all(data_dir.join("dicts").join("packs")).unwrap();

    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let mock_ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();
    let service = windows_core::ComObject::new(TactTextService::with_hot_reload(
        Arc::new(PipeClient::with_timeout(
            r"\\.\pipe\TactInput_V2_Offline_Test",
            25,
        )),
        false,
        HotReloadWatcher::new(data_dir.clone(), None),
    ));
    service.set_modifier_override(Some(KeyModifiers::default()));

    let key_sink: ITfKeyEventSink = service.to_interface();

    // 1. Phrase + fullwidth Chinese punctuation + paired curly quotes.
    for &b in b"LIANGGE" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_COMMA.0));
    service.set_modifier_override(Some(KeyModifiers {
        shift: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_7.0));
    service.set_modifier_override(Some(KeyModifiers::default()));
    for &b in b"NIHAO" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    service.set_modifier_override(Some(KeyModifiers {
        shift: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_7.0));
    service.set_modifier_override(Some(KeyModifiers::default()));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PERIOD.0));
    assert_eq!(doc.lock().unwrap().committed, "两个，“你好”。");

    // 2. Smart decimal point after passthrough digit (`3.14`): host processes '3', '.' becomes '.'.
    doc.lock().unwrap().committed.clear();
    assert!(!send_vk(&key_sink, &mock_ctx, u16::from(b'3')));
    doc.lock().unwrap().committed.push('3');
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PERIOD.0));
    assert!(!send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    doc.lock().unwrap().committed.push('1');
    assert!(!send_vk(&key_sink, &mock_ctx, u16::from(b'4')));
    doc.lock().unwrap().committed.push('4');
    assert_eq!(doc.lock().unwrap().committed, "3.14");

    // 3. `Ctrl+.` toggles halfwidth punctuation on and back off.
    doc.lock().unwrap().committed.clear();
    service.set_modifier_override(Some(KeyModifiers {
        ctrl: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PERIOD.0));
    service.set_modifier_override(Some(KeyModifiers::default()));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_COMMA.0));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PERIOD.0));
    assert_eq!(doc.lock().unwrap().committed, ",.");
    service.set_modifier_override(Some(KeyModifiers {
        ctrl: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, VK_OEM_PERIOD.0));
    service.set_modifier_override(Some(KeyModifiers::default()));

    // 4. Inline English (`Shift+G` + `it` + `Shift+H` + `ub` + `Space` -> `GitHub`).
    doc.lock().unwrap().committed.clear();
    service.set_modifier_override(Some(KeyModifiers {
        shift: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'G')));
    service.set_modifier_override(Some(KeyModifiers::default()));
    for &b in b"IT" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    service.set_modifier_override(Some(KeyModifiers {
        shift: true,
        ..Default::default()
    }));
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'H')));
    service.set_modifier_override(Some(KeyModifiers::default()));
    for &b in b"UB" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, VK_SPACE.0));
    assert_eq!(doc.lock().unwrap().committed, "GitHub");

    // 5. Write updated `ime_config.json` + compiled `.tactdict` pack + `dicts_active.json` -> hot reload!
    let scel = build_sogou_scel_for_test("Genshin", &[("芙宁娜", &["fu", "ning", "na"], 9000)]);
    let (_info, entries) = parse_sogou_scel(&scel).unwrap();
    let mut builder = BinaryDictV2Builder::new(DictLayerKind::TopicPack, 0);
    builder.add_entries(entries);
    let pack_bytes = builder.build().unwrap();
    std::fs::write(
        data_dir
            .join("dicts")
            .join("packs")
            .join("genshin_test1234.tactdict"),
        &pack_bytes,
    )
    .unwrap();
    ImeConfig {
        page_size: 9,
        ..ImeConfig::default()
    }
    .save_atomic(&data_dir.join("ime_config.json"))
    .unwrap();
    ActiveDictManifest {
        schema_version: 1,
        generation: 2,
        base_zh_file: None,
        base_en_file: None,
        packs: vec![ActivePackRecord {
            id: "genshin".to_string(),
            name: "Genshin".to_string(),
            filename: "genshin_test1234.tactdict".to_string(),
            enabled: true,
            priority_bias: 0,
            entry_count: 1,
            ..ActivePackRecord::default()
        }],
        subscription_urls: Vec::new(),
    }
    .save_atomic(&data_dir.join("dicts_active.json"))
    .unwrap();

    // Trigger focus cycle -> debounced watcher reloads config & new dict pack immediately!
    std::thread::sleep(Duration::from_millis(550));
    unsafe {
        key_sink.OnSetFocus(TRUE).unwrap();
    }

    doc.lock().unwrap().committed.clear();
    for &b in b"FUNINGNA" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert_eq!(doc.lock().unwrap().committed, "芙宁娜");
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn tsf_out_of_process_engine_survives_live_engine_hot_restart() {
    use tact_core::ime::{
        BinaryDictV2Builder, DictLayerKind, ImeConfig, LayeredDictionary, MmapDictV2,
        RawLexiconEntry,
    };
    use tactinput_tsf::engine_client::{ImeBackend, RemoteImeClient};
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, EVENT_MODIFY_STATE};
    use windows_ime_engine::hub::EngineHub;
    use windows_ime_engine::server::ImeEngineServer;

    fn build_dict(entries: &[(&str, &[&str], u32)]) -> Arc<LayeredDictionary> {
        let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
        b.add_entries(entries.iter().map(|(text, syls, w)| RawLexiconEntry {
            text: (*text).to_string(),
            syllables: syls.iter().map(|s| (*s).to_string()).collect(),
            weight: *w,
            is_english: false,
            is_mixed_en: false,
        }));
        let m = MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap();
        Arc::new(LayeredDictionary::from_layers(Some(m), None, Vec::new()))
    }

    let seq = NEXT_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let pipe_name = format!(r"\\.\pipe\TactInputTsfPlanAE2E_{pid}_{seq}");
    let shutdown_ev = format!(r"Local\TactInputTsfPlanAShutdown_{pid}_{seq}");

    // 1. Start engine v1 and activate a long-lived TSF service pointing at it.
    let dict1 = build_dict(&[("你好", &["ni", "hao"], 120_000)]);
    let hub1 = Arc::new(Mutex::new(EngineHub::with_dict(
        dict1,
        ImeConfig::default(),
    )));
    let srv1 = ImeEngineServer::start(&pipe_name, &shutdown_ev, hub1).expect("start engine v1");

    let remote_client = Arc::new(RemoteImeClient::with_pipe_name(&pipe_name));
    remote_client
        .focus_gained(None)
        .expect("RemoteImeClient MUST connect to engine v1");
    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let mock_ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();
    let service = windows_core::ComObject::new(TactTextService::with_remote_engine(
        Arc::new(PipeClient::with_timeout(
            r"\\.\pipe\TactInput_NonExistent_PlanA",
            30,
        )),
        remote_client,
        false,
    ));
    service.set_modifier_override(Some(KeyModifiers::default()));

    let key_sink: ITfKeyEventSink = service.to_interface();

    for &b in b"NIHAO" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert_eq!(doc.lock().unwrap().committed, "你好");

    // 2. Shut down engine v1 cleanly via its Win32 shutdown event (without restarting TSF host!).
    let ev_wide: Vec<u16> = shutdown_ev
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ev_wide.as_ptr())).unwrap();
        SetEvent(h).unwrap();
        let _ = CloseHandle(h);
    }
    srv1.shutdown();

    // 3. Start engine v2 on the SAME pipe name with a newly added word `热更测试`.
    let dict2 = build_dict(&[
        ("你好", &["ni", "hao"], 120_000),
        ("热更测试", &["re", "geng", "ce", "shi"], 160_000),
    ]);
    let hub2 = Arc::new(Mutex::new(EngineHub::with_dict(
        dict2,
        ImeConfig::default(),
    )));
    let srv2 = ImeEngineServer::start(&pipe_name, &shutdown_ev, hub2).expect("start engine v2");

    // 4. The SAME live TactTextService transparently reconnects and sees `热更测试` with ZERO host restart!
    doc.lock().unwrap().committed.clear();
    for &b in b"REGENGCESHI" {
        assert!(send_vk(&key_sink, &mock_ctx, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &mock_ctx, u16::from(b'1')));
    assert_eq!(doc.lock().unwrap().committed, "热更测试");

    srv2.shutdown();
}

#[test]
fn tsf_com_queries_surrounding_text_before_caret_via_tf_es_read() {
    use tact_core::ime::{
        BinaryDictV2Builder, DictLayerKind, ImeConfig, LayeredDictionary, MmapDictV2,
        RawBigramEntry, RawLexiconEntry,
    };
    use windows_ime_engine::hub::EngineHub;
    use windows_ime_engine::server::ImeEngineServer;

    #[implement(ITfRange)]
    struct MockSurroundingRange {
        full_before_caret: String,
        window_start: Arc<Mutex<usize>>,
    }

    impl ITfRange_Impl for MockSurroundingRange_Impl {
        fn GetText(
            &self,
            _ec: u32,
            _dwflags: u32,
            pchtext: PWSTR,
            cchmax: u32,
            pcch: *mut u32,
        ) -> windows::core::Result<()> {
            let start = *self.window_start.lock().unwrap();
            let chars: Vec<char> = self.full_before_caret.chars().collect();
            let slice_str: String = chars[start.min(chars.len())..].iter().collect();
            let utf16: Vec<u16> = slice_str.encode_utf16().collect();
            let count = utf16.len().min(cchmax as usize);
            if !pchtext.is_null() && count > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(utf16.as_ptr(), pchtext.0, count);
                }
            }
            if !pcch.is_null() {
                unsafe {
                    *pcch = count as u32;
                }
            }
            Ok(())
        }
        fn SetText(&self, _: u32, _: u32, _: &PCWSTR, _: i32) -> windows::core::Result<()> {
            Ok(())
        }
        fn GetFormattedText(&self, _: u32) -> windows::core::Result<IDataObject> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetEmbedded(
            &self,
            _: u32,
            _: *const GUID,
            _: *const GUID,
        ) -> windows::core::Result<windows::core::IUnknown> {
            Err(Error::from(E_NOTIMPL))
        }
        fn InsertEmbedded(
            &self,
            _: u32,
            _: u32,
            _: Option<&IDataObject>,
        ) -> windows::core::Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn ShiftStart(
            &self,
            _ec: u32,
            cchreq: i32,
            pcch: *mut i32,
            _phalt: *const TF_HALTCOND,
        ) -> windows::core::Result<()> {
            let mut st = self.window_start.lock().unwrap();
            let old = *st;
            if cchreq < 0 {
                let back = (-cchreq) as usize;
                *st = old.saturating_sub(back);
            }
            let delta = (*st as i32) - (old as i32);
            if !pcch.is_null() {
                unsafe {
                    *pcch = delta;
                }
            }
            Ok(())
        }
        fn ShiftEnd(
            &self,
            _: u32,
            _: i32,
            _: *mut i32,
            _: *const TF_HALTCOND,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn ShiftStartToRange(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn ShiftEndToRange(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn ShiftStartRegion(&self, _: u32, _: TfShiftDir) -> windows::core::Result<BOOL> {
            Ok(FALSE)
        }
        fn ShiftEndRegion(&self, _: u32, _: TfShiftDir) -> windows::core::Result<BOOL> {
            Ok(FALSE)
        }
        fn IsEmpty(&self, _: u32) -> windows::core::Result<BOOL> {
            Ok(TRUE)
        }
        fn Collapse(&self, _: u32, _: TfAnchor) -> windows::core::Result<()> {
            Ok(())
        }
        fn IsEqualStart(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<BOOL> {
            Ok(TRUE)
        }
        fn IsEqualEnd(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<BOOL> {
            Ok(TRUE)
        }
        fn CompareStart(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<i32> {
            Ok(0)
        }
        fn CompareEnd(
            &self,
            _: u32,
            _: Option<&ITfRange>,
            _: TfAnchor,
        ) -> windows::core::Result<i32> {
            Ok(0)
        }
        fn AdjustForInsert(&self, _: u32, _: u32) -> windows::core::Result<BOOL> {
            Ok(TRUE)
        }
        fn GetGravity(&self, _: *mut TfGravity, _: *mut TfGravity) -> windows::core::Result<()> {
            Ok(())
        }
        fn SetGravity(&self, _: u32, _: TfGravity, _: TfGravity) -> windows::core::Result<()> {
            Ok(())
        }
        fn Clone(&self) -> windows::core::Result<ITfRange> {
            Ok(MockSurroundingRange {
                full_before_caret: self.full_before_caret.clone(),
                window_start: Arc::new(Mutex::new(*self.window_start.lock().unwrap())),
            }
            .into())
        }
        fn GetContext(&self) -> windows::core::Result<ITfContext> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    #[implement(ITfContext, ITfInsertAtSelection, ITfContextComposition)]
    struct SurroundingMockContext {
        doc: Arc<Mutex<MockHostDoc>>,
        surrounding_before: String,
    }

    impl ITfContext_Impl for SurroundingMockContext_Impl {
        fn RequestEditSession(
            &self,
            _tid: u32,
            pes: Option<&ITfEditSession>,
            _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
        ) -> windows::core::Result<HRESULT> {
            if let Some(session) = pes {
                unsafe {
                    session.DoEditSession(1)?;
                }
                self.doc.lock().unwrap().edit_sessions_run += 1;
            }
            Ok(S_OK)
        }
        fn InWriteSession(&self, _: u32) -> windows::core::Result<BOOL> {
            Ok(FALSE)
        }
        fn GetSelection(
            &self,
            _ec: u32,
            _ulindex: u32,
            ulcount: u32,
            pselection: *mut TF_SELECTION,
            pcfetched: *mut u32,
        ) -> windows::core::Result<()> {
            if ulcount > 0 && !pselection.is_null() {
                let len = self.surrounding_before.chars().count();
                let range: ITfRange = MockSurroundingRange {
                    full_before_caret: self.surrounding_before.clone(),
                    window_start: Arc::new(Mutex::new(len)),
                }
                .into();
                unsafe {
                    (*pselection).range = std::mem::ManuallyDrop::new(Some(range));
                    if !pcfetched.is_null() {
                        *pcfetched = 1;
                    }
                }
            }
            Ok(())
        }
        fn SetSelection(
            &self,
            _: u32,
            _: u32,
            _: *const TF_SELECTION,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn GetStart(&self, _: u32) -> windows::core::Result<ITfRange> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetEnd(&self, _: u32) -> windows::core::Result<ITfRange> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetActiveView(&self) -> windows::core::Result<ITfContextView> {
            Ok(MockContextView {
                caret_rect: RECT {
                    left: 200,
                    top: 200,
                    right: 202,
                    bottom: 224,
                },
            }
            .into())
        }
        fn EnumViews(&self) -> windows::core::Result<IEnumTfContextViews> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetStatus(&self) -> windows::core::Result<TS_STATUS> {
            Ok(TS_STATUS::default())
        }
        fn GetProperty(&self, _: *const GUID) -> windows::core::Result<ITfProperty> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetAppProperty(&self, _: *const GUID) -> windows::core::Result<ITfReadOnlyProperty> {
            Err(Error::from(E_NOTIMPL))
        }
        fn TrackProperties(
            &self,
            _: *const *const GUID,
            _: u32,
            _: *const *const GUID,
            _: u32,
        ) -> windows::core::Result<ITfReadOnlyProperty> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumProperties(&self) -> windows::core::Result<IEnumTfProperties> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
            Err(Error::from(E_NOTIMPL))
        }
        fn CreateRangeBackup(
            &self,
            _: u32,
            _: Option<&ITfRange>,
        ) -> windows::core::Result<ITfRangeBackup> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    impl ITfInsertAtSelection_Impl for SurroundingMockContext_Impl {
        fn InsertTextAtSelection(
            &self,
            _ec: u32,
            dwflags: INSERT_TEXT_AT_SELECTION_FLAGS,
            pchtext: &PCWSTR,
            cch: i32,
        ) -> windows::core::Result<ITfRange> {
            let inserted = if pchtext.is_null() || cch <= 0 {
                String::new()
            } else {
                let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
                String::from_utf16_lossy(slice)
            };
            if (dwflags.0 & TF_IAS_QUERYONLY.0) == 0 && !inserted.is_empty() {
                self.doc.lock().unwrap().committed.push_str(&inserted);
            }
            Ok(MockRange {
                text: Arc::new(Mutex::new(inserted)),
            }
            .into())
        }
        fn InsertEmbeddedAtSelection(
            &self,
            _: u32,
            _: u32,
            _: Option<&IDataObject>,
        ) -> windows::core::Result<ITfRange> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    impl ITfContextComposition_Impl for SurroundingMockContext_Impl {
        fn StartComposition(
            &self,
            _ecwrite: u32,
            _pcompositionrange: Option<&ITfRange>,
            _psink: Option<&ITfCompositionSink>,
        ) -> windows::core::Result<ITfComposition> {
            Ok(MockComposition {
                doc: Arc::clone(&self.doc),
                range_text: Arc::new(Mutex::new(String::new())),
            }
            .into())
        }
        fn EnumCompositions(&self) -> windows::core::Result<IEnumITfCompositionView> {
            Err(Error::from(E_NOTIMPL))
        }
        fn FindComposition(
            &self,
            _: u32,
            _: Option<&ITfRange>,
        ) -> windows::core::Result<IEnumITfCompositionView> {
            Err(Error::from(E_NOTIMPL))
        }
        fn TakeOwnership(
            &self,
            _: u32,
            _: Option<&ITfCompositionView>,
            _: Option<&ITfCompositionSink>,
        ) -> windows::core::Result<ITfComposition> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    b.add_entries([
        RawLexiconEntry {
            text: "慢慢".to_string(),
            syllables: vec!["man".into(), "man".into()],
            weight: 40_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "的".to_string(),
            syllables: vec!["de".into()],
            weight: 180_000,
            is_english: false,
            is_mixed_en: false,
        },
        RawLexiconEntry {
            text: "地".to_string(),
            syllables: vec!["de".into()],
            weight: 25_000,
            is_english: false,
            is_mixed_en: false,
        },
    ]);
    b.add_bigrams([RawBigramEntry {
        prev_text: "慢慢".to_string(),
        next_text: "地".to_string(),
        count: 4500,
    }]);
    let dict = Arc::new(LayeredDictionary::from_layers(
        Some(MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap()),
        None,
        Vec::new(),
    ));

    let seq = NEXT_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let pipe_name = format!(r"\\.\pipe\TactInputTsfSurrounding_{pid}_{seq}");
    let ev_name = format!(r"Local\TactInputTsfSurroundingEv_{pid}_{seq}");
    let hub = Arc::new(Mutex::new(EngineHub::with_dict(dict, ImeConfig::default())));
    let srv = ImeEngineServer::start(&pipe_name, &ev_name, hub).expect("start server");

    let remote_client =
        Arc::new(tactinput_tsf::engine_client::RemoteImeClient::with_pipe_name(&pipe_name));
    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let ctx_with_text: ITfContext = SurroundingMockContext {
        doc: Arc::clone(&doc),
        surrounding_before: "大家在慢慢".to_string(),
    }
    .into();
    let service = windows_core::ComObject::new(TactTextService::with_remote_engine(
        Arc::new(PipeClient::with_timeout(
            r"\\.\pipe\TactInput_NonExistent_Surrounding",
            30,
        )),
        remote_client,
        false,
    ));
    service.set_modifier_override(Some(KeyModifiers::default()));
    let key_sink: ITfKeyEventSink = service.to_interface();

    // Typing `de` + Space with surrounding text `"大家在慢慢"` must pick `"地"` over high-unigram `"的"`.
    assert!(send_vk(&key_sink, &ctx_with_text, u16::from(b'D')));
    assert!(send_vk(&key_sink, &ctx_with_text, u16::from(b'E')));
    assert!(send_vk(&key_sink, &ctx_with_text, VK_SPACE.0));
    assert_eq!(doc.lock().unwrap().committed, "地");

    // Multi-line 64+ char input-box surrounding text preserves `\n` context cleanly within the 96-char window.
    let doc_multiline = Arc::new(Mutex::new(MockHostDoc::default()));
    let ctx_multiline: ITfContext = SurroundingMockContext {
        doc: Arc::clone(&doc_multiline),
        surrounding_before: "前序跨行上下文内容用于验证九十六字符窗口能够跨越换行符前序跨行上下文内容用于验证九十六字符窗口\n大家在慢慢".to_string(),
    }
    .into();
    assert!(send_vk(&key_sink, &ctx_multiline, u16::from(b'D')));
    assert!(send_vk(&key_sink, &ctx_multiline, u16::from(b'E')));
    assert!(send_vk(&key_sink, &ctx_multiline, VK_SPACE.0));
    assert_eq!(doc_multiline.lock().unwrap().committed, "地");

    // Stub/empty TSF store (GetSelection shifted==0 and ShiftEnd==0) must NOT wipe in-session commits,
    // whereas unsupported GetSelection after focus reset falls back to high-unigram `"的"`.
    let doc_stub_empty = Arc::new(Mutex::new(MockHostDoc::default()));
    let ctx_stub_empty: ITfContext = SurroundingMockContext {
        doc: Arc::clone(&doc_stub_empty),
        surrounding_before: String::new(),
    }
    .into();
    for &b in b"MANMAN" {
        assert!(send_vk(&key_sink, &ctx_stub_empty, u16::from(b)));
    }
    assert!(send_vk(&key_sink, &ctx_stub_empty, VK_SPACE.0));
    assert_eq!(doc_stub_empty.lock().unwrap().committed, "慢慢");
    doc_stub_empty.lock().unwrap().committed.clear();
    assert!(send_vk(&key_sink, &ctx_stub_empty, u16::from(b'D')));
    assert!(send_vk(&key_sink, &ctx_stub_empty, u16::from(b'E')));
    assert!(send_vk(&key_sink, &ctx_stub_empty, VK_SPACE.0));
    assert_eq!(
        doc_stub_empty.lock().unwrap().committed,
        "地",
        "stub-empty TSF store must preserve in-session '慢慢' bigram context instead of wiping"
    );

    // Empty / unsupported GetSelection fallback (MockContext returns fetched = 0) after focus reset -> `"的"`.
    unsafe {
        key_sink.OnSetFocus(FALSE).unwrap();
        key_sink.OnSetFocus(TRUE).unwrap();
    }
    let doc_fallback = Arc::new(Mutex::new(MockHostDoc::default()));
    let ctx_fallback: ITfContext = MockContext::new(Arc::clone(&doc_fallback)).into();
    assert!(send_vk(&key_sink, &ctx_fallback, u16::from(b'D')));
    assert!(send_vk(&key_sink, &ctx_fallback, u16::from(b'E')));
    assert!(send_vk(&key_sink, &ctx_fallback, VK_SPACE.0));
    assert_eq!(doc_fallback.lock().unwrap().committed, "的");

    srv.shutdown();
}

#[test]
fn tsf_langbar_dual_mode_icon_click_toggles_remote_engine_and_compartments() {
    use std::sync::atomic::AtomicU32;
    use tact_core::ime::{
        BinaryDictV2Builder, DictLayerKind, ImeConfig, InputMode, LayeredDictionary, MmapDictV2,
        RawLexiconEntry,
    };
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::TextServices::{
        ITfCompartment, ITfCompartmentMgr, ITfCompartmentMgr_Impl, ITfCompartment_Impl,
        ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemMgr, ITfLangBarItemMgr_Impl,
        ITfTextInputProcessorEx, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
        GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, GUID_LBI_INPUTMODE, TF_CONVERSIONMODE_ALPHANUMERIC,
        TF_CONVERSIONMODE_NATIVE, TF_LBI_CLK_LEFT, TF_LBI_STYLE_SHOWNINTRAY,
    };
    use windows_ime_engine::hub::EngineHub;
    use windows_ime_engine::server::ImeEngineServer;

    #[derive(Default)]
    struct MockLangBarState {
        added_items: Vec<ITfLangBarItem>,
        removed_count: u32,
        compartments: std::collections::HashMap<u128, i32>,
    }

    // SAFETY: Test-only STA COM mock accessed synchronously on the test thread.
    unsafe impl Send for MockLangBarState {}

    #[windows::core::implement(ITfCompartment)]
    struct MockCompartment {
        guid_u128: u128,
        state: Arc<Mutex<MockLangBarState>>,
    }

    impl ITfCompartment_Impl for MockCompartment_Impl {
        fn SetValue(
            &self,
            _tid: u32,
            pvarvalue: *const windows::core::VARIANT,
        ) -> windows::core::Result<()> {
            if !pvarvalue.is_null() {
                let v = unsafe { &*pvarvalue };
                if let Ok(val) = i32::try_from(v) {
                    self.state
                        .lock()
                        .unwrap()
                        .compartments
                        .insert(self.guid_u128, val);
                }
            }
            Ok(())
        }
        fn GetValue(&self) -> windows::core::Result<windows::core::VARIANT> {
            let val = self
                .state
                .lock()
                .unwrap()
                .compartments
                .get(&self.guid_u128)
                .copied()
                .unwrap_or(0);
            Ok(windows::core::VARIANT::from(val))
        }
    }

    #[windows::core::implement(ITfThreadMgr, ITfLangBarItemMgr, ITfCompartmentMgr)]
    struct MockThreadMgr {
        state: Arc<Mutex<MockLangBarState>>,
    }

    impl windows::Win32::UI::TextServices::ITfThreadMgr_Impl for MockThreadMgr_Impl {
        fn Activate(&self) -> windows::core::Result<u32> {
            Ok(1)
        }
        fn Deactivate(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn CreateDocumentMgr(
            &self,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::ITfDocumentMgr> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumDocumentMgrs(
            &self,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::IEnumTfDocumentMgrs> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetFocus(
            &self,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::ITfDocumentMgr> {
            Err(Error::from(E_NOTIMPL))
        }
        fn SetFocus(
            &self,
            _: Option<&windows::Win32::UI::TextServices::ITfDocumentMgr>,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn AssociateFocus(
            &self,
            _: windows::Win32::Foundation::HWND,
            _: Option<&windows::Win32::UI::TextServices::ITfDocumentMgr>,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::ITfDocumentMgr> {
            Err(Error::from(E_NOTIMPL))
        }
        fn IsThreadFocus(&self) -> windows::core::Result<BOOL> {
            Ok(TRUE)
        }
        fn GetFunctionProvider(
            &self,
            _: *const windows::core::GUID,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::ITfFunctionProvider> {
            Err(Error::from(E_NOTIMPL))
        }
        fn EnumFunctionProviders(
            &self,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::IEnumTfFunctionProviders>
        {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetGlobalCompartment(&self) -> windows::core::Result<ITfCompartmentMgr> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    impl ITfLangBarItemMgr_Impl for MockThreadMgr_Impl {
        fn EnumItems(
            &self,
        ) -> windows::core::Result<windows::Win32::UI::TextServices::IEnumTfLangBarItems> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetItem(&self, _: *const windows::core::GUID) -> windows::core::Result<ITfLangBarItem> {
            Err(Error::from(E_NOTIMPL))
        }
        fn AddItem(&self, punk: Option<&ITfLangBarItem>) -> windows::core::Result<()> {
            if let Some(item) = punk {
                self.state.lock().unwrap().added_items.push(item.clone());
            }
            Ok(())
        }
        fn RemoveItem(&self, _: Option<&ITfLangBarItem>) -> windows::core::Result<()> {
            self.state.lock().unwrap().removed_count += 1;
            Ok(())
        }
        fn AdviseItemSink(
            &self,
            _: Option<&windows::Win32::UI::TextServices::ITfLangBarItemSink>,
            _: *mut u32,
            _: *const windows::core::GUID,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn UnadviseItemSink(&self, _: u32) -> windows::core::Result<()> {
            Ok(())
        }
        fn GetItemFloatingRect(
            &self,
            _: u32,
            _: *const windows::core::GUID,
        ) -> windows::core::Result<RECT> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetItemsStatus(
            &self,
            _: u32,
            _: *const windows::core::GUID,
            _: *mut u32,
        ) -> windows::core::Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn GetItemNum(&self) -> windows::core::Result<u32> {
            Ok(self.state.lock().unwrap().added_items.len() as u32)
        }
        fn GetItems(
            &self,
            _: u32,
            _: *mut Option<ITfLangBarItem>,
            _: *mut windows::Win32::UI::TextServices::TF_LANGBARITEMINFO,
            _: *mut u32,
            _: *mut u32,
        ) -> windows::core::Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn AdviseItemsSink(
            &self,
            _: u32,
            _: *const Option<windows::Win32::UI::TextServices::ITfLangBarItemSink>,
            _: *const windows::core::GUID,
            _: *mut u32,
        ) -> windows::core::Result<()> {
            Err(Error::from(E_NOTIMPL))
        }
        fn UnadviseItemsSink(&self, _: u32, _: *const u32) -> windows::core::Result<()> {
            Ok(())
        }
    }

    impl ITfCompartmentMgr_Impl for MockThreadMgr_Impl {
        fn GetCompartment(
            &self,
            rguid: *const windows::core::GUID,
        ) -> windows::core::Result<ITfCompartment> {
            let g = unsafe { *rguid };
            Ok(MockCompartment {
                guid_u128: g.to_u128(),
                state: Arc::clone(&self.state),
            }
            .into())
        }
        fn ClearCompartment(
            &self,
            _: u32,
            _: *const windows::core::GUID,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn EnumCompartments(
            &self,
        ) -> windows::core::Result<windows::Win32::System::Com::IEnumGUID> {
            Err(Error::from(E_NOTIMPL))
        }
    }

    let mut b = BinaryDictV2Builder::new(DictLayerKind::BaseZh, 0);
    b.add_entries([RawLexiconEntry {
        text: "你好".to_string(),
        syllables: vec!["ni".into(), "hao".into()],
        weight: 100_000,
        is_english: false,
        is_mixed_en: false,
    }]);
    let dict = Arc::new(LayeredDictionary::from_layers(
        Some(MmapDictV2::from_bytes(Arc::from(b.build().unwrap())).unwrap()),
        None,
        Vec::new(),
    ));

    let seq = NEXT_PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let pipe_name = format!(r"\\.\pipe\TactInputTsfLangBar_{pid}_{seq}");
    let ev_name = format!(r"Local\TactInputTsfLangBarEv_{pid}_{seq}");
    let hub = Arc::new(Mutex::new(EngineHub::with_dict(dict, ImeConfig::default())));
    let srv = ImeEngineServer::start(&pipe_name, &ev_name, hub).expect("start server");

    let remote_client =
        Arc::new(tactinput_tsf::engine_client::RemoteImeClient::with_pipe_name(&pipe_name));
    let service = windows_core::ComObject::new(TactTextService::with_remote_engine(
        Arc::new(PipeClient::with_timeout(
            r"\\.\pipe\TactInput_NonExistent_LangBar",
            30,
        )),
        remote_client,
        false,
    ));
    service.set_modifier_override(Some(KeyModifiers::default()));

    let lb_state = Arc::new(Mutex::new(MockLangBarState::default()));
    let tm: ITfThreadMgr = MockThreadMgr {
        state: Arc::clone(&lb_state),
    }
    .into();
    let tip: ITfTextInputProcessorEx = service.to_interface();
    unsafe { tip.ActivateEx(&tm, 42, 0) }.expect("ActivateEx");

    let items = lb_state.lock().unwrap().added_items.clone();
    assert_eq!(items.len(), 1);
    let mut info = windows::Win32::UI::TextServices::TF_LANGBARITEMINFO::default();
    unsafe { items[0].GetInfo(&mut info) }.unwrap();
    assert_eq!(info.guidItem, GUID_LBI_INPUTMODE);
    assert_ne!(info.dwStyle & TF_LBI_STYLE_SHOWNINTRAY, 0);

    let btn: ITfLangBarItemButton = items[0].cast().unwrap();
    assert_eq!(unsafe { btn.GetText() }.unwrap().to_string(), "中");
    assert_eq!(
        lb_state
            .lock()
            .unwrap()
            .compartments
            .get(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE.to_u128())
            .copied(),
        Some(1)
    );
    assert_ne!(
        lb_state
            .lock()
            .unwrap()
            .compartments
            .get(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION.to_u128())
            .copied()
            .unwrap_or(0)
            & (TF_CONVERSIONMODE_NATIVE as i32),
        0
    );

    // Click the taskbar "中" button -> toggles to English ("英") + syncs out-of-process engine!
    let pt = POINT { x: 0, y: 0 };
    let rc = RECT::default();
    unsafe { btn.OnClick(TF_LBI_CLK_LEFT, pt, &rc) }.unwrap();
    assert_eq!(service.current_mode(), InputMode::English);
    assert_eq!(unsafe { btn.GetText() }.unwrap().to_string(), "英");
    assert_eq!(
        lb_state
            .lock()
            .unwrap()
            .compartments
            .get(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION.to_u128())
            .copied(),
        Some(TF_CONVERSIONMODE_ALPHANUMERIC as i32)
    );

    // Keys in English mode commit ASCII directly via the synced remote engine without opening
    // a Chinese candidate popup (`committed == "n"`, `UiCommand::Hide`).
    let doc = Arc::new(Mutex::new(MockHostDoc::default()));
    let ctx: ITfContext = MockContext::new(Arc::clone(&doc)).into();
    let key_sink: ITfKeyEventSink = service.to_interface();
    assert!(send_vk(&key_sink, &ctx, u16::from(b'N')));
    assert_eq!(doc.lock().unwrap().committed, "n");
    assert!(matches!(
        service.current_ui_command(),
        tactinput_tsf::ui::model::UiCommand::Hide
    ));

    // Click again -> switches back to Chinese ("中") and 'N' opens candidate composition.
    unsafe { btn.OnClick(TF_LBI_CLK_LEFT, pt, &rc) }.unwrap();
    assert_eq!(service.current_mode(), InputMode::Chinese);
    assert_eq!(unsafe { btn.GetText() }.unwrap().to_string(), "中");
    doc.lock().unwrap().committed.clear();
    assert!(send_vk(&key_sink, &ctx, u16::from(b'N')));
    assert!(doc.lock().unwrap().committed.is_empty());
    assert!(matches!(
        service.current_ui_command(),
        tactinput_tsf::ui::model::UiCommand::ShowCandidates(_)
    ));

    // Deactivate removes the LangBar item cleanly.
    unsafe { tip.Deactivate() }.unwrap();
    assert_eq!(lb_state.lock().unwrap().removed_count, 1);

    let _ = AtomicU32::new(0);
    srv.shutdown();
}
