//! Non-invasive in-process Windows TSF COM Host benchmark harness for commercial IMEs
//! (豆包输入法 / 微信输入法 WeType) vs TactInput (`PinyinEngineV2`).
//!
//! Hosts registered 64-bit TSF InprocServer32 TIPs directly inside our process using
//! documented Windows TSF COM interfaces (`ITfThreadMgrEx`, `ITfKeystrokeMgr`,
//! `ITfCompartmentMgr`, `ITfUIElementMgr`, `ITfDocumentMgr`, `ITfContext`, `ITfRange`)
//! on an invisible offscreen host window without stealing user focus or committing text
//! (every query ends with `VK_ESCAPE`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tact_core::ime::config::ImeConfig;
use tact_core::ime::dict_v2::{LayeredDictionary, MmapDictV2};
use tact_core::ime::{InputEngine, KeyEvent, PinyinEngineV2};
use windows::core::{implement, w, Error, Interface, BSTR, GUID, HRESULT, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{
    BOOL, E_FAIL, E_INVALIDARG, E_NOTIMPL, FALSE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT,
    S_OK, TRUE, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IDataObject, IEnumGUID, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, MAPVK_VK_TO_VSC, VK_0, VK_A, VK_ESCAPE, VK_OEM_7, VK_SPACE,
};
use windows::Win32::UI::TextServices::{
    IEnumITfCompositionView, IEnumTfContextViews, IEnumTfContexts, IEnumTfDocumentMgrs,
    IEnumTfFunctionProviders, IEnumTfLangBarItems, IEnumTfProperties, IEnumTfUIElements,
    ITfCandidateListUIElement, ITfCompartment, ITfCompartmentMgr, ITfCompartmentMgr_Impl,
    ITfCompartment_Impl, ITfComposition, ITfCompositionSink, ITfCompositionView,
    ITfCompositionView_Impl, ITfComposition_Impl, ITfContext, ITfContextComposition,
    ITfContextComposition_Impl, ITfContextView, ITfContextView_Impl, ITfContext_Impl,
    ITfDocumentMgr, ITfDocumentMgr_Impl, ITfEditSession, ITfFnSearchCandidateProvider,
    ITfFunctionProvider, ITfInsertAtSelection, ITfInsertAtSelection_Impl, ITfKeyEventSink,
    ITfKeystrokeMgr, ITfKeystrokeMgr_Impl, ITfLangBarItem, ITfLangBarItemMgr,
    ITfLangBarItemMgr_Impl, ITfLangBarItemSink, ITfProperty, ITfRange, ITfRangeBackup,
    ITfRange_Impl, ITfReadOnlyProperty, ITfReadingInformationUIElement, ITfSource, ITfSource_Impl,
    ITfTextInputProcessor, ITfTextInputProcessorEx, ITfThreadMgr, ITfThreadMgrEventSink,
    ITfThreadMgrEx, ITfThreadMgrEx_Impl, ITfThreadMgr_Impl, ITfUIElement, ITfUIElementMgr,
    ITfUIElementMgr_Impl, TfAnchor, TfGravity, TfShiftDir, GUID_COMPARTMENT_EMPTYCONTEXT,
    GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
    GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_NONE,
    TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_CONVERSIONMODE_NATIVE, TF_HALTCOND, TF_IAS_QUERYONLY,
    TF_LANGBARITEMINFO, TF_PRESERVEDKEY, TF_SELECTION, TF_SELECTIONSTYLE,
    TF_TMAE_UIELEMENTENABLEDONLY, TS_STATUS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    PeekMessageW, RegisterClassW, TranslateMessage, HCURSOR, HICON, HMENU, MSG, PM_REMOVE,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
};

#[derive(Clone, Copy, Debug)]
struct TipTarget {
    name: &'static str,
    clsid: GUID,
}

const TIP_TARGETS: &[TipTarget] = &[
    TipTarget {
        name: "tactinput_com",
        clsid: GUID::from_u128(0x7a4c5419_6e10_4b8e_9c21_107a0c700001),
    },
    TipTarget {
        name: "doubao",
        clsid: GUID::from_u128(0x9d2b2e2b_3c93_4d2f_9d35_6eeb85f0d2b0),
    },
    TipTarget {
        name: "wetype",
        clsid: GUID::from_u128(0x86598fb9_66a2_463e_b9c2_aeb906d477ad),
    },
];

fn find_tip(name: &str) -> Option<TipTarget> {
    TIP_TARGETS
        .iter()
        .copied()
        .find(|t| t.name.eq_ignore_ascii_case(name))
}

#[derive(Default)]
struct SharedHostState {
    // Active TIP sinks
    key_sink: Option<ITfKeyEventSink>,
    tm_sinks: Vec<(u32, ITfThreadMgrEventSink)>,
    next_sink_cookie: u32,

    // UI elements
    next_ui_id: u32,
    ui_elements: HashMap<u32, ITfUIElement>,

    // Compartments
    compartments: HashMap<u128, VARIANT>,
    active_flags: u32,

    // Per-query captured results
    candidates: Vec<String>,
    total_count: u32,
    begin_ui_calls: u32,
    update_ui_calls: u32,
    last_update_at: Option<Instant>,
    inline_preedit: String,
    reading_info: String,
    committed: String,
    composition_active: bool,
    edit_sessions: u32,
}

impl SharedHostState {
    fn new_with_defaults() -> Self {
        let mut st = Self {
            next_sink_cookie: 100,
            next_ui_id: 1,
            active_flags: TF_TMAE_UIELEMENTENABLEDONLY,
            ..Default::default()
        };
        st.reset_compartments();
        st
    }

    fn reset_compartments(&mut self) {
        self.compartments.clear();
        self.compartments.insert(
            GUID_COMPARTMENT_KEYBOARD_OPENCLOSE.to_u128(),
            VARIANT::from(1i32),
        );
        self.compartments.insert(
            GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION.to_u128(),
            VARIANT::from(TF_CONVERSIONMODE_NATIVE as i32),
        );
        self.compartments.insert(
            GUID_COMPARTMENT_KEYBOARD_DISABLED.to_u128(),
            VARIANT::from(0i32),
        );
        self.compartments
            .insert(GUID_COMPARTMENT_EMPTYCONTEXT.to_u128(), VARIANT::from(0i32));
    }

    fn reset_for_tip(state: &Rc<RefCell<Self>>) {
        let (_k, _s, _u) = {
            let mut st = state.borrow_mut();
            let k = st.key_sink.take();
            let s = std::mem::take(&mut st.tm_sinks);
            let u = std::mem::take(&mut st.ui_elements);
            st.reset_compartments();
            st.reset_query();
            (k, s, u)
        };
    }

    fn reset_query(&mut self) {
        self.candidates.clear();
        self.total_count = 0;
        self.begin_ui_calls = 0;
        self.update_ui_calls = 0;
        self.last_update_at = None;
        self.inline_preedit.clear();
        self.reading_info.clear();
        self.committed.clear();
        self.composition_active = false;
        self.edit_sessions = 0;
    }
}

#[implement(ITfCompartment, ITfSource)]
struct HostCompartment {
    guid: GUID,
    state: Rc<RefCell<SharedHostState>>,
}

impl ITfCompartment_Impl for HostCompartment_Impl {
    fn SetValue(&self, _tid: u32, pvarvalue: *const VARIANT) -> windows_core::Result<()> {
        if !pvarvalue.is_null() {
            let v = unsafe { &*pvarvalue }.clone();
            self.state
                .borrow_mut()
                .compartments
                .insert(self.guid.to_u128(), v);
        }
        Ok(())
    }

    fn GetValue(&self) -> windows_core::Result<VARIANT> {
        let st = self.state.borrow();
        Ok(st
            .compartments
            .get(&self.guid.to_u128())
            .cloned()
            .unwrap_or_default())
    }
}

impl ITfSource_Impl for HostCompartment_Impl {
    fn AdviseSink(
        &self,
        _riid: *const GUID,
        _punk: Option<&windows_core::IUnknown>,
    ) -> windows_core::Result<u32> {
        let mut st = self.state.borrow_mut();
        st.next_sink_cookie += 1;
        Ok(st.next_sink_cookie)
    }

    fn UnadviseSink(&self, _dwcookie: u32) -> windows_core::Result<()> {
        Ok(())
    }
}

#[implement(ITfRange)]
struct HostRange {
    text: Rc<RefCell<String>>,
}

impl ITfRange_Impl for HostRange_Impl {
    fn GetText(
        &self,
        _ec: u32,
        _dwflags: u32,
        pchtext: PWSTR,
        cchmax: u32,
        pcch: *mut u32,
    ) -> windows_core::Result<()> {
        let s = self.text.borrow();
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let count = utf16.len().min(cchmax as usize);
        if !pchtext.is_null() && count > 0 {
            unsafe {
                std::ptr::copy_nonoverlapping(utf16.as_ptr(), pchtext.0, count);
            }
        }
        if !pcch.is_null() {
            unsafe { *pcch = count as u32 };
        }
        Ok(())
    }

    fn SetText(
        &self,
        _ec: u32,
        _dwflags: u32,
        pchtext: &PCWSTR,
        cch: i32,
    ) -> windows_core::Result<()> {
        let slice = if pchtext.is_null() || cch <= 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) }
        };
        *self.text.borrow_mut() = String::from_utf16_lossy(slice);
        Ok(())
    }

    fn GetFormattedText(&self, _ec: u32) -> windows_core::Result<IDataObject> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetEmbedded(
        &self,
        _ec: u32,
        _rguidservice: *const GUID,
        _riid: *const GUID,
    ) -> windows_core::Result<windows_core::IUnknown> {
        Err(Error::from(E_NOTIMPL))
    }

    fn InsertEmbedded(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Option<&IDataObject>,
    ) -> windows_core::Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn ShiftStart(
        &self,
        _ec: u32,
        _cchreq: i32,
        pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> windows_core::Result<()> {
        if !pcch.is_null() {
            unsafe { *pcch = 0 };
        }
        Ok(())
    }

    fn ShiftEnd(
        &self,
        _ec: u32,
        _cchreq: i32,
        pcch: *mut i32,
        _phalt: *const TF_HALTCOND,
    ) -> windows_core::Result<()> {
        if !pcch.is_null() {
            unsafe { *pcch = 0 };
        }
        Ok(())
    }

    fn ShiftStartToRange(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn ShiftEndToRange(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn ShiftStartRegion(&self, _ec: u32, _dir: TfShiftDir) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn ShiftEndRegion(&self, _ec: u32, _dir: TfShiftDir) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn IsEmpty(&self, _ec: u32) -> windows_core::Result<BOOL> {
        Ok(BOOL::from(self.text.borrow().is_empty()))
    }

    fn Collapse(&self, _ec: u32, _apos: TfAnchor) -> windows_core::Result<()> {
        Ok(())
    }

    fn IsEqualStart(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<BOOL> {
        Ok(TRUE)
    }

    fn IsEqualEnd(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<BOOL> {
        Ok(TRUE)
    }

    fn CompareStart(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<i32> {
        Ok(0)
    }

    fn CompareEnd(
        &self,
        _ec: u32,
        _pwith: Option<&ITfRange>,
        _apos: TfAnchor,
    ) -> windows_core::Result<i32> {
        Ok(0)
    }

    fn AdjustForInsert(&self, _ec: u32, _cchinsert: u32) -> windows_core::Result<BOOL> {
        Ok(TRUE)
    }

    fn GetGravity(
        &self,
        _pgstart: *mut TfGravity,
        _pgend: *mut TfGravity,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn SetGravity(
        &self,
        _ec: u32,
        _gstart: TfGravity,
        _gend: TfGravity,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn Clone(&self) -> windows_core::Result<ITfRange> {
        Ok(HostRange {
            text: Rc::clone(&self.text),
        }
        .into())
    }

    fn GetContext(&self) -> windows_core::Result<ITfContext> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(ITfComposition, ITfCompositionView)]
struct HostComposition {
    owner: GUID,
    range_text: Rc<RefCell<String>>,
    state: Rc<RefCell<SharedHostState>>,
}

impl ITfComposition_Impl for HostComposition_Impl {
    fn GetRange(&self) -> windows_core::Result<ITfRange> {
        Ok(HostRange {
            text: Rc::clone(&self.range_text),
        }
        .into())
    }

    fn ShiftStart(&self, _ecwrite: u32, _pnewstart: Option<&ITfRange>) -> windows_core::Result<()> {
        Ok(())
    }

    fn ShiftEnd(&self, _ecwrite: u32, _pnewend: Option<&ITfRange>) -> windows_core::Result<()> {
        Ok(())
    }

    fn EndComposition(&self, _ecwrite: u32) -> windows_core::Result<()> {
        let final_text = {
            let mut rt = self.range_text.borrow_mut();
            std::mem::take(&mut *rt)
        };
        let mut st = self.state.borrow_mut();
        st.composition_active = false;
        if !final_text.is_empty() {
            st.committed.push_str(&final_text);
            st.last_update_at = Some(Instant::now());
        }
        Ok(())
    }
}

impl ITfCompositionView_Impl for HostComposition_Impl {
    fn GetOwnerClsid(&self) -> windows_core::Result<GUID> {
        Ok(self.owner)
    }

    fn GetRange(&self) -> windows_core::Result<ITfRange> {
        Ok(HostRange {
            text: Rc::clone(&self.range_text),
        }
        .into())
    }
}

#[implement(ITfContextView)]
struct HostContextView {
    hwnd: HWND,
}

impl ITfContextView_Impl for HostContextView_Impl {
    fn GetRangeFromPoint(
        &self,
        _ec: u32,
        _ppt: *const POINT,
        _dwflags: u32,
    ) -> windows_core::Result<ITfRange> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetTextExt(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
        prc: *mut RECT,
        pfclipped: *mut BOOL,
    ) -> windows_core::Result<()> {
        if !prc.is_null() {
            unsafe {
                *prc = RECT {
                    left: -1200,
                    top: 220,
                    right: -1198,
                    bottom: 244,
                };
            }
        }
        if !pfclipped.is_null() {
            unsafe { *pfclipped = FALSE };
        }
        Ok(())
    }

    fn GetScreenExt(&self) -> windows_core::Result<RECT> {
        Ok(RECT {
            left: -1400,
            top: 100,
            right: -600,
            bottom: 700,
        })
    }

    fn GetWnd(&self) -> windows_core::Result<HWND> {
        Ok(self.hwnd)
    }
}

#[implement(
    ITfContext,
    ITfInsertAtSelection,
    ITfContextComposition,
    ITfSource,
    ITfCompartmentMgr
)]
struct HostContext {
    hwnd: HWND,
    doc_mgr: Rc<RefCell<Option<ITfDocumentMgr>>>,
    active_range_text: Rc<RefCell<Option<Rc<RefCell<String>>>>>,
    state: Rc<RefCell<SharedHostState>>,
}

impl ITfContext_Impl for HostContext_Impl {
    fn RequestEditSession(
        &self,
        _tid: u32,
        pes: Option<&ITfEditSession>,
        _dwflags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    ) -> windows_core::Result<HRESULT> {
        if let Some(session) = pes {
            let hr = unsafe { session.DoEditSession(1) };
            {
                let mut st = self.state.borrow_mut();
                st.edit_sessions += 1;
                if let Some(ref rt) = *self.active_range_text.borrow() {
                    let s = rt.borrow().clone();
                    if !s.is_empty() {
                        st.inline_preedit = s;
                    }
                }
            }
            return match hr {
                Ok(()) => Ok(S_OK),
                Err(e) => Ok(e.code()),
            };
        }
        Ok(S_OK)
    }

    fn InWriteSession(&self, _tid: u32) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn GetSelection(
        &self,
        _ec: u32,
        ulindex: u32,
        ulcount: u32,
        pselection: *mut TF_SELECTION,
        pcfetched: *mut u32,
    ) -> windows_core::Result<()> {
        if ulindex != 0 && ulindex != u32::MAX {
            return Err(Error::from(E_INVALIDARG));
        }
        if ulcount > 0 && !pselection.is_null() {
            let range: ITfRange = HostRange {
                text: Rc::new(RefCell::new(String::new())),
            }
            .into();
            unsafe {
                *pselection = TF_SELECTION {
                    range: std::mem::ManuallyDrop::new(Some(range)),
                    style: TF_SELECTIONSTYLE {
                        ase: TF_AE_NONE,
                        fInterimChar: FALSE,
                    },
                };
            }
            if !pcfetched.is_null() {
                unsafe { *pcfetched = 1 };
            }
        } else if !pcfetched.is_null() {
            unsafe { *pcfetched = 0 };
        }
        Ok(())
    }

    fn SetSelection(
        &self,
        _ec: u32,
        _ulcount: u32,
        _pselection: *const TF_SELECTION,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn GetStart(&self, _ec: u32) -> windows_core::Result<ITfRange> {
        Ok(HostRange {
            text: Rc::new(RefCell::new(String::new())),
        }
        .into())
    }

    fn GetEnd(&self, _ec: u32) -> windows_core::Result<ITfRange> {
        Ok(HostRange {
            text: Rc::new(RefCell::new(String::new())),
        }
        .into())
    }

    fn GetActiveView(&self) -> windows_core::Result<ITfContextView> {
        Ok(HostContextView { hwnd: self.hwnd }.into())
    }

    fn EnumViews(&self) -> windows_core::Result<IEnumTfContextViews> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetStatus(&self) -> windows_core::Result<TS_STATUS> {
        Ok(TS_STATUS::default())
    }

    fn GetProperty(&self, _guidprop: *const GUID) -> windows_core::Result<ITfProperty> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetAppProperty(&self, _guidprop: *const GUID) -> windows_core::Result<ITfReadOnlyProperty> {
        Err(Error::from(E_NOTIMPL))
    }

    fn TrackProperties(
        &self,
        _prgprop: *const *const GUID,
        _cprop: u32,
        _prgappprop: *const *const GUID,
        _cappprop: u32,
    ) -> windows_core::Result<ITfReadOnlyProperty> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumProperties(&self) -> windows_core::Result<IEnumTfProperties> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetDocumentMgr(&self) -> windows_core::Result<ITfDocumentMgr> {
        self.doc_mgr
            .borrow()
            .clone()
            .ok_or_else(|| Error::from(E_FAIL))
    }

    fn CreateRangeBackup(
        &self,
        _ec: u32,
        _prange: Option<&ITfRange>,
    ) -> windows_core::Result<ITfRangeBackup> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfInsertAtSelection_Impl for HostContext_Impl {
    fn InsertTextAtSelection(
        &self,
        _ec: u32,
        dwflags: INSERT_TEXT_AT_SELECTION_FLAGS,
        pchtext: &PCWSTR,
        cch: i32,
    ) -> windows_core::Result<ITfRange> {
        let inserted = if pchtext.is_null() || cch <= 0 {
            String::new()
        } else {
            let slice = unsafe { std::slice::from_raw_parts(pchtext.0, cch as usize) };
            String::from_utf16_lossy(slice)
        };

        if (dwflags.0 & TF_IAS_QUERYONLY.0) == 0 && !inserted.is_empty() {
            let mut st = self.state.borrow_mut();
            st.committed.push_str(&inserted);
        }

        Ok(HostRange {
            text: Rc::new(RefCell::new(inserted)),
        }
        .into())
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _ec: u32,
        _dwflags: u32,
        _pdataobject: Option<&IDataObject>,
    ) -> windows_core::Result<ITfRange> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfContextComposition_Impl for HostContext_Impl {
    fn StartComposition(
        &self,
        _ecwrite: u32,
        _pcompositionrange: Option<&ITfRange>,
        _psink: Option<&ITfCompositionSink>,
    ) -> windows_core::Result<ITfComposition> {
        let range_text = Rc::new(RefCell::new(String::new()));
        *self.active_range_text.borrow_mut() = Some(Rc::clone(&range_text));
        self.state.borrow_mut().composition_active = true;
        Ok(HostComposition {
            owner: GUID::zeroed(),
            range_text,
            state: Rc::clone(&self.state),
        }
        .into())
    }

    fn EnumCompositions(&self) -> windows_core::Result<IEnumITfCompositionView> {
        Err(Error::from(E_NOTIMPL))
    }

    fn FindComposition(
        &self,
        _ecread: u32,
        _ptestrange: Option<&ITfRange>,
    ) -> windows_core::Result<IEnumITfCompositionView> {
        Err(Error::from(E_NOTIMPL))
    }

    fn TakeOwnership(
        &self,
        _ecwrite: u32,
        _pcomposition: Option<&ITfCompositionView>,
        _psink: Option<&ITfCompositionSink>,
    ) -> windows_core::Result<ITfComposition> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfSource_Impl for HostContext_Impl {
    fn AdviseSink(
        &self,
        _riid: *const GUID,
        _punk: Option<&windows_core::IUnknown>,
    ) -> windows_core::Result<u32> {
        let mut st = self.state.borrow_mut();
        st.next_sink_cookie += 1;
        Ok(st.next_sink_cookie)
    }

    fn UnadviseSink(&self, _dwcookie: u32) -> windows_core::Result<()> {
        Ok(())
    }
}

impl ITfCompartmentMgr_Impl for HostContext_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> windows_core::Result<ITfCompartment> {
        let guid = if rguid.is_null() {
            GUID::zeroed()
        } else {
            unsafe { *rguid }
        };
        Ok(HostCompartment {
            guid,
            state: Rc::clone(&self.state),
        }
        .into())
    }

    fn ClearCompartment(&self, _tid: u32, _rguid: *const GUID) -> windows_core::Result<()> {
        Ok(())
    }

    fn EnumCompartments(&self) -> windows_core::Result<IEnumGUID> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(ITfDocumentMgr)]
struct HostDocumentMgr {
    top_context: ITfContext,
}

impl ITfDocumentMgr_Impl for HostDocumentMgr_Impl {
    fn CreateContext(
        &self,
        _tidowner: u32,
        _dwflags: u32,
        _punk: Option<&windows_core::IUnknown>,
        ppic: *mut Option<ITfContext>,
        pectextstore: *mut u32,
    ) -> windows_core::Result<()> {
        if !ppic.is_null() {
            unsafe { *ppic = Some(self.top_context.clone()) };
        }
        if !pectextstore.is_null() {
            unsafe { *pectextstore = 1 };
        }
        Ok(())
    }

    fn Push(&self, _pic: Option<&ITfContext>) -> windows_core::Result<()> {
        Ok(())
    }

    fn Pop(&self, _dwflags: u32) -> windows_core::Result<()> {
        Ok(())
    }

    fn GetTop(&self) -> windows_core::Result<ITfContext> {
        Ok(self.top_context.clone())
    }

    fn GetBase(&self) -> windows_core::Result<ITfContext> {
        Ok(self.top_context.clone())
    }

    fn EnumContexts(&self) -> windows_core::Result<IEnumTfContexts> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(
    ITfThreadMgr,
    ITfThreadMgrEx,
    ITfKeystrokeMgr,
    ITfSource,
    ITfCompartmentMgr,
    ITfUIElementMgr,
    ITfLangBarItemMgr
)]
struct HostThreadMgr {
    doc_mgr: ITfDocumentMgr,
    state: Rc<RefCell<SharedHostState>>,
}

impl HostThreadMgr {
    fn extract_ui_element(&self, elem: &ITfUIElement) {
        if let Ok(cand_list) = elem.cast::<ITfCandidateListUIElement>() {
            let count = unsafe { cand_list.GetCount() }.unwrap_or(0);
            let take = count.min(9);
            let mut out = Vec::with_capacity(take as usize);
            for i in 0..take {
                if let Ok(bstr) = unsafe { cand_list.GetString(i) } {
                    let s = bstr.to_string();
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
            }
            let mut st = self.state.borrow_mut();
            st.total_count = count;
            if !out.is_empty() || st.candidates.is_empty() {
                st.candidates = out;
            }
            st.last_update_at = Some(Instant::now());
        } else if let Ok(reading) = elem.cast::<ITfReadingInformationUIElement>() {
            if let Ok(bstr) = unsafe { reading.GetString() } {
                let s = bstr.to_string();
                if !s.is_empty() {
                    let mut st = self.state.borrow_mut();
                    st.reading_info = s;
                    st.last_update_at = Some(Instant::now());
                }
            }
        }
    }
}

impl ITfThreadMgr_Impl for HostThreadMgr_Impl {
    fn Activate(&self) -> windows_core::Result<u32> {
        Ok(1)
    }

    fn Deactivate(&self) -> windows_core::Result<()> {
        Ok(())
    }

    fn CreateDocumentMgr(&self) -> windows_core::Result<ITfDocumentMgr> {
        Ok(self.doc_mgr.clone())
    }

    fn EnumDocumentMgrs(&self) -> windows_core::Result<IEnumTfDocumentMgrs> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetFocus(&self) -> windows_core::Result<ITfDocumentMgr> {
        Ok(self.doc_mgr.clone())
    }

    fn SetFocus(&self, _pdimfocus: Option<&ITfDocumentMgr>) -> windows_core::Result<()> {
        Ok(())
    }

    fn AssociateFocus(
        &self,
        _hwnd: HWND,
        _pdimnew: Option<&ITfDocumentMgr>,
    ) -> windows_core::Result<ITfDocumentMgr> {
        Ok(self.doc_mgr.clone())
    }

    fn IsThreadFocus(&self) -> windows_core::Result<BOOL> {
        Ok(TRUE)
    }

    fn GetFunctionProvider(
        &self,
        _clsid: *const GUID,
    ) -> windows_core::Result<ITfFunctionProvider> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFunctionProviders(&self) -> windows_core::Result<IEnumTfFunctionProviders> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetGlobalCompartment(&self) -> windows_core::Result<ITfCompartmentMgr> {
        unsafe { self.cast::<ITfThreadMgr>()? }.cast()
    }
}

impl ITfThreadMgrEx_Impl for HostThreadMgr_Impl {
    fn ActivateEx(&self, ptid: *mut u32, _dwflags: u32) -> windows_core::Result<()> {
        if !ptid.is_null() {
            unsafe { *ptid = 1 };
        }
        Ok(())
    }

    fn GetActiveFlags(&self) -> windows_core::Result<u32> {
        Ok(self.state.borrow().active_flags)
    }
}

impl ITfLangBarItemMgr_Impl for HostThreadMgr_Impl {
    fn EnumItems(&self) -> windows_core::Result<IEnumTfLangBarItems> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetItem(&self, _rguid: *const GUID) -> windows_core::Result<ITfLangBarItem> {
        Err(Error::from(E_NOTIMPL))
    }

    fn AddItem(&self, _punk: Option<&ITfLangBarItem>) -> windows_core::Result<()> {
        Ok(())
    }

    fn RemoveItem(&self, _punk: Option<&ITfLangBarItem>) -> windows_core::Result<()> {
        Ok(())
    }

    fn AdviseItemSink(
        &self,
        _punk: Option<&ITfLangBarItemSink>,
        pdwcookie: *mut u32,
        _rguiditem: *const GUID,
    ) -> windows_core::Result<()> {
        if !pdwcookie.is_null() {
            let mut st = self.state.borrow_mut();
            st.next_sink_cookie += 1;
            unsafe { *pdwcookie = st.next_sink_cookie };
        }
        Ok(())
    }

    fn UnadviseItemSink(&self, _dwcookie: u32) -> windows_core::Result<()> {
        Ok(())
    }

    fn GetItemFloatingRect(
        &self,
        _dwthreadid: u32,
        _rguid: *const GUID,
    ) -> windows_core::Result<RECT> {
        Ok(RECT {
            left: -1200,
            top: 220,
            right: -1100,
            bottom: 248,
        })
    }

    fn GetItemsStatus(
        &self,
        ulcount: u32,
        _prgguid: *const GUID,
        pdwstatus: *mut u32,
    ) -> windows_core::Result<()> {
        if !pdwstatus.is_null() {
            for i in 0..ulcount as usize {
                unsafe { *pdwstatus.add(i) = 0 };
            }
        }
        Ok(())
    }

    fn GetItemNum(&self) -> windows_core::Result<u32> {
        Ok(0)
    }

    fn GetItems(
        &self,
        _ulcount: u32,
        _ppitem: *mut Option<ITfLangBarItem>,
        _pinfo: *mut TF_LANGBARITEMINFO,
        _pdwstatus: *mut u32,
        pcfetched: *mut u32,
    ) -> windows_core::Result<()> {
        if !pcfetched.is_null() {
            unsafe { *pcfetched = 0 };
        }
        Ok(())
    }

    fn AdviseItemsSink(
        &self,
        ulcount: u32,
        _ppunk: *const Option<ITfLangBarItemSink>,
        _pguiditem: *const GUID,
        pdwcookie: *mut u32,
    ) -> windows_core::Result<()> {
        if !pdwcookie.is_null() {
            let mut st = self.state.borrow_mut();
            for i in 0..ulcount as usize {
                st.next_sink_cookie += 1;
                unsafe { *pdwcookie.add(i) = st.next_sink_cookie };
            }
        }
        Ok(())
    }

    fn UnadviseItemsSink(&self, _ulcount: u32, _pdwcookie: *const u32) -> windows_core::Result<()> {
        Ok(())
    }
}

impl ITfKeystrokeMgr_Impl for HostThreadMgr_Impl {
    fn AdviseKeyEventSink(
        &self,
        _tid: u32,
        psink: Option<&ITfKeyEventSink>,
        _fforeground: BOOL,
    ) -> windows_core::Result<()> {
        self.state.borrow_mut().key_sink = psink.cloned();
        Ok(())
    }

    fn UnadviseKeyEventSink(&self, _tid: u32) -> windows_core::Result<()> {
        self.state.borrow_mut().key_sink = None;
        Ok(())
    }

    fn GetForeground(&self) -> windows_core::Result<GUID> {
        Ok(GUID::zeroed())
    }

    fn TestKeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn TestKeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn KeyDown(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn KeyUp(&self, _wparam: WPARAM, _lparam: LPARAM) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn GetPreservedKey(
        &self,
        _pic: Option<&ITfContext>,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows_core::Result<GUID> {
        Err(Error::from(E_NOTIMPL))
    }

    fn IsPreservedKey(
        &self,
        _rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }

    fn PreserveKey(
        &self,
        _tid: u32,
        _rguid: *const GUID,
        _prekey: *const TF_PRESERVEDKEY,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn UnpreserveKey(
        &self,
        _rguid: *const GUID,
        _pprekey: *const TF_PRESERVEDKEY,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn SetPreservedKeyDescription(
        &self,
        _rguid: *const GUID,
        _pchdesc: &PCWSTR,
        _cchdesc: u32,
    ) -> windows_core::Result<()> {
        Ok(())
    }

    fn GetPreservedKeyDescription(&self, _rguid: *const GUID) -> windows_core::Result<BSTR> {
        Ok(BSTR::new())
    }

    fn SimulatePreservedKey(
        &self,
        _pic: Option<&ITfContext>,
        _rguid: *const GUID,
    ) -> windows_core::Result<BOOL> {
        Ok(FALSE)
    }
}

impl ITfSource_Impl for HostThreadMgr_Impl {
    fn AdviseSink(
        &self,
        riid: *const GUID,
        punk: Option<&windows_core::IUnknown>,
    ) -> windows_core::Result<u32> {
        let mut st = self.state.borrow_mut();
        st.next_sink_cookie += 1;
        let cookie = st.next_sink_cookie;
        if !riid.is_null() {
            let iid = unsafe { *riid };
            if iid == ITfThreadMgrEventSink::IID {
                if let Some(unk) = punk {
                    if let Ok(tm_sink) = unk.cast::<ITfThreadMgrEventSink>() {
                        st.tm_sinks.push((cookie, tm_sink));
                    }
                }
            }
        }
        Ok(cookie)
    }

    fn UnadviseSink(&self, dwcookie: u32) -> windows_core::Result<()> {
        self.state
            .borrow_mut()
            .tm_sinks
            .retain(|(c, _)| *c != dwcookie);
        Ok(())
    }
}

impl ITfCompartmentMgr_Impl for HostThreadMgr_Impl {
    fn GetCompartment(&self, rguid: *const GUID) -> windows_core::Result<ITfCompartment> {
        let guid = if rguid.is_null() {
            GUID::zeroed()
        } else {
            unsafe { *rguid }
        };
        Ok(HostCompartment {
            guid,
            state: Rc::clone(&self.state),
        }
        .into())
    }

    fn ClearCompartment(&self, _tid: u32, _rguid: *const GUID) -> windows_core::Result<()> {
        Ok(())
    }

    fn EnumCompartments(&self) -> windows_core::Result<IEnumGUID> {
        Err(Error::from(E_NOTIMPL))
    }
}

impl ITfUIElementMgr_Impl for HostThreadMgr_Impl {
    fn BeginUIElement(
        &self,
        pelement: Option<&ITfUIElement>,
        pbshow: *mut BOOL,
        pdwuielementid: *mut u32,
    ) -> windows_core::Result<()> {
        if !pbshow.is_null() {
            unsafe { *pbshow = FALSE };
        }
        let id = {
            let mut st = self.state.borrow_mut();
            let id = st.next_ui_id;
            st.next_ui_id += 1;
            st.begin_ui_calls += 1;
            if let Some(elem) = pelement {
                st.ui_elements.insert(id, elem.clone());
            }
            id
        };
        if !pdwuielementid.is_null() {
            unsafe { *pdwuielementid = id };
        }
        if let Some(elem) = pelement {
            self.extract_ui_element(elem);
        }
        Ok(())
    }

    fn UpdateUIElement(&self, dwuielementid: u32) -> windows_core::Result<()> {
        let elem = {
            let mut st = self.state.borrow_mut();
            st.update_ui_calls += 1;
            st.ui_elements.get(&dwuielementid).cloned()
        };
        if let Some(elem) = elem {
            self.extract_ui_element(&elem);
        }
        Ok(())
    }

    fn EndUIElement(&self, dwuielementid: u32) -> windows_core::Result<()> {
        self.state.borrow_mut().ui_elements.remove(&dwuielementid);
        Ok(())
    }

    fn GetUIElement(&self, dwuielementid: u32) -> windows_core::Result<ITfUIElement> {
        self.state
            .borrow()
            .ui_elements
            .get(&dwuielementid)
            .cloned()
            .ok_or_else(|| Error::from(E_INVALIDARG))
    }

    fn EnumUIElements(&self) -> windows_core::Result<IEnumTfUIElements> {
        Err(Error::from(E_NOTIMPL))
    }
}

fn _assert_unused() {}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn create_offscreen_host_window() -> windows_core::Result<HWND> {
    let hmod = unsafe { GetModuleHandleW(None)? };
    let hinst: HINSTANCE = hmod.into();
    let cls_name = w!("TactInputTsfComHost");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        hCursor: HCURSOR::default(),
        hIcon: HICON::default(),
        hbrBackground: HBRUSH::default(),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: cls_name,
        ..Default::default()
    };
    let _ = unsafe { RegisterClassW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            cls_name,
            w!("TactInput TSF COM Host"),
            WS_OVERLAPPEDWINDOW,
            -32000,
            -32000,
            400,
            300,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        )?
    };
    if hwnd.0.is_null() {
        return Err(Error::from(E_FAIL));
    }
    Ok(hwnd)
}

fn pump_messages_for(duration: Duration) {
    let deadline = Instant::now() + duration;
    let mut msg = MSG::default();
    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn ascii_to_vk_scan(ch: char) -> Option<(u16, LPARAM)> {
    let vk: u16 = match ch {
        'a'..='z' => VK_A.0 + (ch as u16 - b'a' as u16),
        'A'..='Z' => VK_A.0 + (ch as u16 - b'A' as u16),
        '0'..='9' => VK_0.0 + (ch as u16 - b'0' as u16),
        '\'' => VK_OEM_7.0,
        _ => return None,
    };
    let sc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
    let lparam_down = LPARAM((((sc & 0xFF) << 16) | 1) as isize);
    Some((vk, lparam_down))
}

fn vk_scan_lparam(vk: u16) -> LPARAM {
    let sc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
    LPARAM((((sc & 0xFF) << 16) | 1) as isize)
}

fn deliver_key(
    key_sink: &ITfKeyEventSink,
    context: &ITfContext,
    vk: u16,
    scan_down_lparam: LPARAM,
) -> (bool, bool) {
    let wparam = WPARAM(vk as usize);
    let mut eaten_down = false;
    let test_down = unsafe { key_sink.OnTestKeyDown(context, wparam, scan_down_lparam) };
    if let Ok(b) = test_down {
        if b.as_bool() {
            if let Ok(b2) = unsafe { key_sink.OnKeyDown(context, wparam, scan_down_lparam) } {
                eaten_down = b2.as_bool();
            } else {
                eaten_down = true;
            }
        }
    }
    let up_lparam = LPARAM(((scan_down_lparam.0 as u32) | 0xC000_0000) as isize);
    let mut eaten_up = false;
    if let Ok(b) = unsafe { key_sink.OnTestKeyUp(context, wparam, up_lparam) } {
        if b.as_bool() {
            eaten_up = unsafe { key_sink.OnKeyUp(context, wparam, up_lparam) }
                .map(|v| v.as_bool())
                .unwrap_or(false);
        }
    }
    (eaten_down, eaten_up)
}

struct InProcTsfHost {
    hwnd: HWND,
    state: Rc<RefCell<SharedHostState>>,
    thread_mgr: ITfThreadMgr,
    doc_mgr: ITfDocumentMgr,
    context: ITfContext,
}

impl InProcTsfHost {
    fn new() -> windows_core::Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            return Err(Error::from_hresult(hr));
        }

        let hwnd = create_offscreen_host_window()?;
        let state = Rc::new(RefCell::new(SharedHostState::new_with_defaults()));
        let active_range_text = Rc::new(RefCell::new(None));

        let doc_mgr_slot: Rc<RefCell<Option<ITfDocumentMgr>>> = Rc::new(RefCell::new(None));
        let ctx_obj = HostContext {
            hwnd,
            doc_mgr: Rc::clone(&doc_mgr_slot),
            active_range_text,
            state: Rc::clone(&state),
        };
        let context: ITfContext = ctx_obj.into();
        let doc_mgr: ITfDocumentMgr = HostDocumentMgr {
            top_context: context.clone(),
        }
        .into();
        *doc_mgr_slot.borrow_mut() = Some(doc_mgr.clone());

        // Populate context -> doc_mgr back-pointer via HostContext? Not needed unless GetDocumentMgr called;
        // let's handle GetDocumentMgr cleanly or keep it ready.
        let thread_mgr: ITfThreadMgr = HostThreadMgr {
            doc_mgr: doc_mgr.clone(),
            state: Rc::clone(&state),
        }
        .into();

        Ok(Self {
            hwnd,
            state,
            thread_mgr,
            doc_mgr,
            context,
        })
    }

    fn activate_tip_with_flags(
        &self,
        tip: TipTarget,
        flags: u32,
    ) -> windows_core::Result<(ITfTextInputProcessor, Option<ITfFnSearchCandidateProvider>)> {
        SharedHostState::reset_for_tip(&self.state);
        self.state.borrow_mut().active_flags = flags;
        let unk: windows_core::IUnknown =
            unsafe { CoCreateInstance(&tip.clsid, None, CLSCTX_INPROC_SERVER)? };

        let basic_tip: ITfTextInputProcessor =
            if let Ok(tip_ex) = unk.cast::<ITfTextInputProcessorEx>() {
                unsafe {
                    tip_ex.ActivateEx(&self.thread_mgr, 1, flags)?;
                }
                tip_ex.cast()?
            } else {
                let t: ITfTextInputProcessor = unk.cast()?;
                unsafe { t.Activate(&self.thread_mgr, 1)? };
                t
            };

        let search_provider = unk
            .cast::<ITfFunctionProvider>()
            .ok()
            .and_then(|fp| {
                unsafe { fp.GetFunction(&GUID::zeroed(), &ITfFnSearchCandidateProvider::IID) }.ok()
            })
            .and_then(|u| u.cast::<ITfFnSearchCandidateProvider>().ok());

        // Notify thread manager sinks and key event sink that our context is active & focused.
        let tm_sinks: Vec<ITfThreadMgrEventSink> = self
            .state
            .borrow()
            .tm_sinks
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        for s in tm_sinks {
            let _ = unsafe { s.OnInitDocumentMgr(&self.doc_mgr) };
            let _ = unsafe { s.OnPushContext(&self.context) };
            let _ = unsafe { s.OnSetFocus(&self.doc_mgr, None) };
        }
        let ks_opt = self.state.borrow().key_sink.clone();
        if let Some(ks) = ks_opt {
            let _ = unsafe { ks.OnSetFocus(TRUE) };
        }
        pump_messages_for(Duration::from_millis(60));
        Ok((basic_tip, search_provider))
    }

    fn activate_tip(&self, tip: TipTarget) -> windows_core::Result<ITfTextInputProcessor> {
        let (t, _) = self.activate_tip_with_flags(tip, TF_TMAE_UIELEMENTENABLEDONLY)?;
        Ok(t)
    }

    fn query_search_candidates(sp: &ITfFnSearchCandidateProvider, q: &str) -> Vec<String> {
        let Ok(list) = (unsafe { sp.GetSearchCandidates(&BSTR::from(q), &BSTR::new()) }) else {
            return Vec::new();
        };
        let n = unsafe { list.GetCandidateNum() }.unwrap_or(0).min(9);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Ok(cs) = unsafe { list.GetCandidate(i) } {
                if let Ok(bstr) = unsafe { cs.GetString() } {
                    let s = bstr.to_string();
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
            }
        }
        out
    }

    fn query(
        &self,
        input: &str,
        max_wait_ms: u64,
    ) -> (Vec<String>, String, u32, u32, u32, u32, u128) {
        self.state.borrow_mut().reset_query();
        let ks_opt = self.state.borrow().key_sink.clone();
        let Some(key_sink) = ks_opt else {
            return (Vec::new(), String::new(), 0, 0, 0, 0, 0);
        };

        let t0 = Instant::now();
        let mut eaten_count = 0u32;
        for ch in input.chars() {
            if let Some((vk, lp)) = ascii_to_vk_scan(ch) {
                let (eaten, _) = deliver_key(&key_sink, &self.context, vk, lp);
                if eaten {
                    eaten_count += 1;
                }
                pump_messages_for(Duration::from_millis(1));
            }
        }

        let max_wait = Duration::from_millis(max_wait_ms);
        let settle = Duration::from_millis(18);
        let mut msg = MSG::default();
        loop {
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let elapsed = t0.elapsed();
            let done = {
                let st = self.state.borrow();
                if !st.candidates.is_empty() {
                    st.last_update_at
                        .map(|t| t.elapsed() >= settle)
                        .unwrap_or(false)
                } else {
                    false
                }
            };
            if done || elapsed >= max_wait {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let (cands, inline, total_count, begin_ui, upd_ui) = {
            let st = self.state.borrow();
            (
                st.candidates.clone(),
                st.inline_preedit.clone(),
                st.total_count,
                st.begin_ui_calls,
                st.update_ui_calls,
            )
        };
        let latency_ms = t0.elapsed().as_millis();

        let esc_lp = vk_scan_lparam(VK_ESCAPE.0);
        let _ = deliver_key(&key_sink, &self.context, VK_ESCAPE.0, esc_lp);
        pump_messages_for(Duration::from_millis(8));

        (
            cands,
            inline,
            total_count,
            eaten_count,
            begin_ui,
            upd_ui,
            latency_ms,
        )
    }

    fn query_commit_top1(&self, input: &str, max_wait_ms: u64) -> (String, String, u128) {
        self.state.borrow_mut().reset_query();
        let ks_opt = self.state.borrow().key_sink.clone();
        let Some(key_sink) = ks_opt else {
            return (String::new(), String::new(), 0);
        };

        let t0 = Instant::now();
        for ch in input.chars() {
            if let Some((vk, lp)) = ascii_to_vk_scan(ch) {
                let _ = deliver_key(&key_sink, &self.context, vk, lp);
            }
        }
        pump_messages_for(Duration::from_millis(6));

        let inline_snapshot = self.state.borrow().inline_preedit.clone();

        // Send Space to commit Top-1 into our private in-proc HostContext.
        let space_lp = vk_scan_lparam(VK_SPACE.0);
        let _ = deliver_key(&key_sink, &self.context, VK_SPACE.0, space_lp);

        let wait_deadline = Instant::now() + Duration::from_millis(max_wait_ms);
        let mut msg = MSG::default();
        let mut first_commit_at: Option<Instant> = None;
        loop {
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let has_commit = !self.state.borrow().committed.is_empty();
            if has_commit {
                let t_first = *first_commit_at.get_or_insert_with(Instant::now);
                if t_first.elapsed() >= Duration::from_millis(4) {
                    break;
                }
            }
            if Instant::now() >= wait_deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        let committed = {
            let st = self.state.borrow();
            if !st.committed.is_empty() {
                st.committed.clone()
            } else {
                String::new()
            }
        };
        let latency_ms = t0.elapsed().as_millis();

        // Ensure composition is completely clean before next query.
        if committed.is_empty() || self.state.borrow().composition_active {
            let esc_lp = vk_scan_lparam(VK_ESCAPE.0);
            let _ = deliver_key(&key_sink, &self.context, VK_ESCAPE.0, esc_lp);
            pump_messages_for(Duration::from_millis(4));
        }

        (committed, inline_snapshot, latency_ms)
    }
}

impl Drop for InProcTsfHost {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            CoUninitialize();
        }
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn load_tact_engine() -> PinyinEngineV2 {
    let root = repo_root();
    let zh_path = root.join("assets/dicts/base_zh.tactdict");
    let en_path = root.join("assets/dicts/base_en.tactdict");
    let zh = MmapDictV2::open(&zh_path).expect("open base_zh.tactdict");
    let en = MmapDictV2::open(&en_path).expect("open base_en.tactdict");
    let dict = Arc::new(LayeredDictionary::from_layers(
        Some(zh),
        Some(en),
        Vec::new(),
    ));
    PinyinEngineV2::with_layered_dict(dict, ImeConfig::default())
}

fn query_tact(engine: &mut PinyinEngineV2, input: &str) -> (Vec<String>, u128) {
    let t0 = Instant::now();
    engine.reset();
    for ch in input.chars() {
        engine.process_key(KeyEvent::char_key(ch));
    }
    let cands: Vec<String> = engine
        .all_candidates()
        .into_iter()
        .take(5)
        .map(|c| c.text)
        .collect();
    let us = t0.elapsed().as_micros();
    (cands, us)
}

fn run_probe() {
    let fg_before = unsafe { GetForegroundWindow() };
    println!("FG window before probe: {:?}", fg_before);

    let probe_queries = [
        "nihao",
        "d",
        "s",
        "wsm",
        "jintiantianqizhenhao",
        "fangan",
        "woyongpython",
        "wmoen",
        "zhegeshi",
        "xianzai",
    ];

    let mut tact = load_tact_engine();
    println!("\n=== TactInput (Direct PinyinEngineV2) ===");
    for q in &probe_queries {
        let (cands, us) = query_tact(&mut tact, q);
        println!("  {q:<22} ({us:>5} us) => {cands:?}");
    }

    let host = match InProcTsfHost::new() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Failed to initialize InProcTsfHost: {e:?}");
            return;
        }
    };

    for tip in TIP_TARGETS {
        println!("\n=== In-Proc TSF Probe: {} ===", tip.name);
        let (tip_obj, search_provider) =
            match host.activate_tip_with_flags(*tip, TF_TMAE_UIELEMENTENABLEDONLY) {
                Ok(res) => res,
                Err(e) => {
                    println!("  ActivateEx(UIELEMENTENABLEDONLY) error: {e:?}");
                    match host.activate_tip_with_flags(*tip, 0) {
                        Ok(res2) => res2,
                        Err(e2) => {
                            println!("  ActivateEx(0) error: {e2:?}");
                            continue;
                        }
                    }
                }
            };
        {
            let st = host.state.borrow();
            println!(
                "  key_sink_advised={}, tm_sinks={}, search_candidate_provider={}",
                st.key_sink.is_some(),
                st.tm_sinks.len(),
                search_provider.is_some()
            );
        }
        if let Some(ref sp) = search_provider {
            let sp_cands = InProcTsfHost::query_search_candidates(sp, "nihao");
            println!("  SearchCandidateProvider('nihao') => {sp_cands:?}");
        }
        let mut non_empty = 0usize;
        for q in &probe_queries {
            let (cands, inline, total, eaten, begin_ui, upd_ui, ms) = host.query(q, 250);
            if !cands.is_empty() || !inline.is_empty() {
                non_empty += 1;
            }
            println!(
                "  {q:<22} ({ms:>3} ms eaten={eaten:>2} ui=({begin_ui},{upd_ui}) tot={total:>2}) cands={:?} inline={:?}",
                cands.iter().take(5).collect::<Vec<_>>(),
                inline
            );
        }
        println!(
            "  Summary for {}: {non_empty}/{} non-empty",
            tip.name,
            probe_queries.len()
        );
        let _ = unsafe { tip_obj.Deactivate() };
    }

    let fg_after = unsafe { GetForegroundWindow() };
    println!(
        "\nFG window after probe: {:?} (unchanged={})",
        fg_after,
        fg_before == fg_after
    );
}

struct QueryRow {
    id: String,
    category: String,
    input: String,
    reference: String,
}

fn load_queries(path: &PathBuf, limit: usize) -> Vec<QueryRow> {
    let file = File::open(path).expect("open input queries TSV");
    let reader = BufReader::new(file);
    let mut rows = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.expect("read line");
        let s = line.trim_end_matches(&['\r', '\n'][..]);
        if s.is_empty() {
            continue;
        }
        if idx == 0 && s.starts_with("id\t") {
            continue;
        }
        let parts: Vec<&str> = s.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        rows.push(QueryRow {
            id: parts[0].to_string(),
            category: parts[1].to_string(),
            input: parts[2].to_string(),
            reference: parts.get(3).copied().unwrap_or("").to_string(),
        });
        if rows.len() >= limit {
            break;
        }
    }
    rows
}

fn sanitize_field(s: &str) -> String {
    s.replace(['\t', '\r', '\n', '|'], " ")
}

fn join_cands(cands: &[String]) -> String {
    cands
        .iter()
        .take(5)
        .map(|s| sanitize_field(s))
        .collect::<Vec<_>>()
        .join("|")
}

fn run_probe_space() {
    let fg_before = unsafe { GetForegroundWindow() };
    println!("FG window before --probe-space: {:?}", fg_before);

    let probe_queries = [
        "nihao",
        "d",
        "s",
        "wsm",
        "jintiantianqizhenhao",
        "fangan",
        "woyongpython",
        "wmoen",
        "zhegeshi",
        "xianzai",
    ];

    let mut tact = load_tact_engine();
    let host = InProcTsfHost::new().expect("init InProcTsfHost");
    let tip = find_tip("doubao").expect("doubao tip");
    let tip_obj = host.activate_tip(tip).expect("activate doubao");

    println!("\n=== Space-Commit Probe: Doubao vs TactInput ===");
    let mut non_empty = 0usize;
    let mut sum_ms = 0u128;
    for q in &probe_queries {
        let (t_cands, t_us) = query_tact(&mut tact, q);
        let t_top1 = t_cands.first().map(String::as_str).unwrap_or("");
        let (d_top1, d_inline, d_ms) = host.query_commit_top1(q, 120);
        if !d_top1.is_empty() {
            non_empty += 1;
        }
        sum_ms += d_ms;
        println!(
            "  {q:<22} | Tact=({t_us:>5}us) {t_top1:<12} | Doubao=({d_ms:>3}ms) {d_top1:<12} (inline={d_inline})"
        );
    }
    let avg_ms = sum_ms as f64 / probe_queries.len() as f64;
    let _ = unsafe { tip_obj.Deactivate() };
    let fg_after = unsafe { GetForegroundWindow() };
    println!(
        "\nSummary: {non_empty}/{} committed Chinese text, avg={avg_ms:.1} ms/query, FG unchanged={}",
        probe_queries.len(),
        fg_before == fg_after
    );
}

fn run_bench(ime_csv: &str, input_path: PathBuf, output_path: PathBuf, wait_ms: u64, limit: usize) {
    let rows = load_queries(&input_path, limit);
    let ime_names: Vec<&str> = ime_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut tips = Vec::new();
    for name in &ime_names {
        if let Some(tip) = find_tip(name) {
            tips.push(tip);
        } else {
            panic!("Unknown IME name: {name}");
        }
    }

    println!(
        "Loaded {} queries from {}; benchmarking IMEs {:?} + tactinput (wait_ms={wait_ms})",
        rows.len(),
        input_path.display(),
        ime_names
    );

    let mut tact = load_tact_engine();
    let mut tact_results: Vec<(String, String, u128)> = Vec::with_capacity(rows.len());
    let t_tact = Instant::now();
    for r in &rows {
        let (cands, us) = query_tact(&mut tact, &r.input);
        let top1 = cands.first().cloned().unwrap_or_default();
        tact_results.push((sanitize_field(&top1), join_cands(&cands), us));
    }
    println!(
        "TactInput evaluated {} queries in {:.2}s",
        rows.len(),
        t_tact.elapsed().as_secs_f64()
    );

    let host = InProcTsfHost::new().expect("init InProcTsfHost");
    if let Some(parent) = output_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let out_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&output_path)
        .expect("create output TSV");
    let mut w = BufWriter::new(out_file);

    write!(
        w,
        "id\tcategory\tinput\treference\ttact_top1\ttact_top5\ttact_us"
    )
    .unwrap();
    for tip in &tips {
        write!(w, "\t{0}_top1\t{0}_top5\t{0}_inline\t{0}_ms", tip.name).unwrap();
    }
    writeln!(w).unwrap();
    w.flush().unwrap();

    // Currently supports streaming row-by-row for 1+ commercial IMEs.
    let mut tip_objs = Vec::with_capacity(tips.len());
    for tip in &tips {
        println!("\nActivating {} ...", tip.name);
        let tip_obj = host
            .activate_tip(*tip)
            .unwrap_or_else(|e| panic!("ActivateEx {} failed: {e:?}", tip.name));
        tip_objs.push(tip_obj);
    }

    if tips.len() == 1 {
        let t0 = Instant::now();
        let mut empty_cnt = 0usize;
        for (i, r) in rows.iter().enumerate() {
            let (top1, inline, ms) = host.query_commit_top1(&r.input, wait_ms);
            if top1.is_empty() {
                empty_cnt += 1;
            }
            let c1 = sanitize_field(&top1);
            let inl = sanitize_field(&inline);
            let (ref t1, ref t5, us) = tact_results[i];
            writeln!(
                w,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                sanitize_field(&r.id),
                sanitize_field(&r.category),
                sanitize_field(&r.input),
                sanitize_field(&r.reference),
                t1,
                t5,
                us,
                c1,
                c1,
                inl,
                ms
            )
            .unwrap();
            if (i + 1) % 250 == 0 || i + 1 == rows.len() {
                w.flush().unwrap();
                let rate = (i + 1) as f64 / t0.elapsed().as_secs_f64().max(0.001);
                println!(
                    "  [{}] {}/{} ({:.1}s, {rate:.1} q/s, empty={empty_cnt})",
                    tips[0].name,
                    i + 1,
                    rows.len(),
                    t0.elapsed().as_secs_f64()
                );
            }
        }
    } else {
        let mut commercial_cols: Vec<Vec<(String, String, String, u128)>> =
            vec![Vec::with_capacity(rows.len()); tips.len()];
        for (idx, tip_obj) in tip_objs.drain(..).enumerate() {
            let tip = &tips[idx];
            let t0 = Instant::now();
            for (i, r) in rows.iter().enumerate() {
                let (top1, inline, ms) = host.query_commit_top1(&r.input, wait_ms);
                let c1 = sanitize_field(&top1);
                commercial_cols[idx].push((c1.clone(), c1, sanitize_field(&inline), ms));
                if (i + 1) % 250 == 0 || i + 1 == rows.len() {
                    println!(
                        "  [{}] {}/{} ({:.1}s)",
                        tip.name,
                        i + 1,
                        rows.len(),
                        t0.elapsed().as_secs_f64()
                    );
                }
            }
            let _ = unsafe { tip_obj.Deactivate() };
        }
        for (i, r) in rows.iter().enumerate() {
            let (ref t1, ref t5, us) = tact_results[i];
            write!(
                w,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                sanitize_field(&r.id),
                sanitize_field(&r.category),
                sanitize_field(&r.input),
                sanitize_field(&r.reference),
                t1,
                t5,
                us
            )
            .unwrap();
            for col in &commercial_cols {
                let (ref c1, ref c5, ref inl, ms) = col[i];
                write!(w, "\t{c1}\t{c5}\t{inl}\t{ms}").unwrap();
            }
            writeln!(w).unwrap();
        }
    }

    for tip_obj in tip_objs {
        let _ = unsafe { tip_obj.Deactivate() };
    }
    w.flush().unwrap();
    println!("Wrote benchmark results to {}", output_path.display());
}

fn run_eval_tact_only(oracle_path: PathBuf, output_path: PathBuf) {
    let file = File::open(&oracle_path).expect("open oracle TSV");
    let reader = BufReader::new(file);
    let mut lines = reader.lines();
    let header = lines.next().expect("oracle header").expect("read header");
    let cols: Vec<&str> = header.split('\t').collect();
    let input_idx = cols.iter().position(|&c| c == "input").expect("input col");
    let t1_idx = cols
        .iter()
        .position(|&c| c == "tact_top1")
        .expect("tact_top1 col");
    let t5_idx = cols
        .iter()
        .position(|&c| c == "tact_top5")
        .expect("tact_top5 col");
    let tus_idx = cols
        .iter()
        .position(|&c| c == "tact_us")
        .expect("tact_us col");

    let mut tact = load_tact_engine();
    if let Some(parent) = output_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let out_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&output_path)
        .expect("create reval output TSV");
    let mut w = BufWriter::new(out_file);
    writeln!(w, "{header}").unwrap();

    let t0 = Instant::now();
    let mut count = 0usize;
    for line in lines {
        let line = line.expect("read line");
        if line.trim().is_empty() {
            continue;
        }
        let mut fields: Vec<String> = line.split('\t').map(ToString::to_string).collect();
        if fields.len() <= tus_idx {
            continue;
        }
        let (cands, us) = query_tact(&mut tact, &fields[input_idx]);
        fields[t1_idx] = sanitize_field(cands.first().map(String::as_str).unwrap_or(""));
        fields[t5_idx] = join_cands(&cands);
        fields[tus_idx] = us.to_string();
        writeln!(w, "{}", fields.join("\t")).unwrap();
        count += 1;
    }
    w.flush().unwrap();
    println!(
        "Re-evaluated {count} queries with TactInput in {:.2}s -> {}",
        t0.elapsed().as_secs_f64(),
        output_path.display()
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--probe-space") {
        run_probe_space();
        return;
    }

    if args.iter().any(|a| a == "--probe") {
        run_probe();
        return;
    }

    if args.iter().any(|a| a == "--eval-tact-only") {
        let mut oracle = None;
        let mut output = None;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--oracle" => {
                    oracle = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                }
                "--output" => {
                    output = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                }
                _ => i += 1,
            }
        }
        run_eval_tact_only(
            oracle.expect("--oracle <path> required"),
            output.expect("--output <path> required"),
        );
        return;
    }

    if args.iter().any(|a| a == "--bench") {
        let mut imes = String::from("doubao,wetype");
        let mut input = None;
        let mut output = None;
        let mut wait_ms = 120u64;
        let mut limit = usize::MAX;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--imes" => {
                    imes = args.get(i + 1).cloned().unwrap_or(imes);
                    i += 2;
                }
                "--input" => {
                    input = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                }
                "--output" => {
                    output = args.get(i + 1).map(PathBuf::from);
                    i += 2;
                }
                "--wait-ms" => {
                    wait_ms = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(120);
                    i += 2;
                }
                "--limit" => {
                    limit = args
                        .get(i + 1)
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(usize::MAX);
                    i += 2;
                }
                _ => i += 1,
            }
        }
        run_bench(
            &imes,
            input.expect("--input <path> required"),
            output.expect("--output <path> required"),
            wait_ms,
            limit,
        );
        return;
    }

    eprintln!(
        "Usage:\n  commercial_ime_bench --probe\n  commercial_ime_bench --bench --imes doubao,wetype --input <tsv> --output <tsv> [--wait-ms 120] [--limit N]\n  commercial_ime_bench --eval-tact-only --oracle <tsv> --output <tsv>"
    );
    std::process::exit(2);
}
