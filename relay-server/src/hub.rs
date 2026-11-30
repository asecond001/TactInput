use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::extract::ws::Utf8Bytes;
use bytes::Bytes;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, Notify};

/// Ephemeral opaque payload forwarded untouched between peers in the same room.
///
/// Cloning is O(1) reference-counted with zero payload copying or inspection.
#[derive(Clone)]
pub enum OpaqueFrame {
    Binary(Bytes),
    Text(Utf8Bytes),
}

struct PeerSink {
    tx: mpsc::Sender<OpaqueFrame>,
    slow_close: Arc<Notify>,
}

/// Failure reason when joining a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    ServerFull,
    RoomFull,
}

/// Zero-knowledge in-memory room routing table.
///
/// Rooms and connections live strictly in RAM and are never written to disk
/// or logged with payload content.
pub struct RoomHub {
    rooms: RwLock<HashMap<String, HashMap<u64, PeerSink>>>,
    next_conn_id: AtomicU64,
    total_connections: AtomicUsize,
}

/// Active membership handle returned by [`RoomHub::try_join`].
///
/// Dropping `guard` unregisters the connection and prunes empty rooms even on
/// abnormal exit or task cancellation.
pub struct JoinedPeer {
    pub conn_id: u64,
    pub rx: mpsc::Receiver<OpaqueFrame>,
    pub slow_close: Arc<Notify>,
    pub _guard: RoomGuard,
}

pub struct RoomGuard {
    hub: Arc<RoomHub>,
    room_id: String,
    conn_id: u64,
}

impl Drop for RoomGuard {
    fn drop(&mut self) {
        self.hub.leave(&self.room_id, self.conn_id);
    }
}

impl Default for RoomHub {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomHub {
    pub fn new() -> Self {
        Self {
            rooms: RwLock::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            total_connections: AtomicUsize::new(0),
        }
    }

    /// Register a new ephemeral connection in `room_id`, enforcing global and
    /// per-room connection limits atomically under the room table lock.
    pub fn try_join(
        self: &Arc<Self>,
        room_id: &str,
        max_per_room: usize,
        max_total: usize,
        queue_capacity: usize,
    ) -> Result<JoinedPeer, JoinError> {
        let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());

        let current_total = self.total_connections.load(Ordering::Relaxed);
        if current_total >= max_total {
            return Err(JoinError::ServerFull);
        }

        if let Some(existing) = rooms.get(room_id) {
            if existing.len() >= max_per_room {
                return Err(JoinError::RoomFull);
            }
        }

        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(queue_capacity.max(1));
        let slow_close = Arc::new(Notify::new());

        rooms.entry(room_id.to_owned()).or_default().insert(
            conn_id,
            PeerSink {
                tx,
                slow_close: Arc::clone(&slow_close),
            },
        );
        self.total_connections.fetch_add(1, Ordering::Relaxed);

        Ok(JoinedPeer {
            conn_id,
            rx,
            slow_close,
            _guard: RoomGuard {
                hub: Arc::clone(self),
                room_id: room_id.to_owned(),
                conn_id,
            },
        })
    }

    /// Forward an opaque frame to every OTHER connection in `room_id`.
    ///
    /// Never echoes back to `sender_id`. Non-blocking: slow peers whose bounded
    /// outbound queue is full are signaled to close instead of stalling the room.
    pub fn broadcast(&self, room_id: &str, sender_id: u64, frame: OpaqueFrame) -> usize {
        let rooms = self.rooms.read().unwrap_or_else(|e| e.into_inner());
        let Some(peers) = rooms.get(room_id) else {
            return 0;
        };

        let mut delivered = 0usize;
        for (&peer_id, sink) in peers {
            if peer_id == sender_id {
                continue;
            }
            match sink.tx.try_send(frame.clone()) {
                Ok(()) => delivered += 1,
                Err(TrySendError::Full(_)) => {
                    sink.slow_close.notify_one();
                }
                Err(TrySendError::Closed(_)) => {}
            }
        }
        delivered
    }

    fn leave(&self, room_id: &str, conn_id: u64) {
        let mut rooms = self.rooms.write().unwrap_or_else(|e| e.into_inner());
        let mut removed = false;
        if let Some(peers) = rooms.get_mut(room_id) {
            removed = peers.remove(&conn_id).is_some();
            if peers.is_empty() {
                rooms.remove(room_id);
            }
        }
        if removed {
            self.total_connections.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Number of non-empty rooms currently active in memory.
    pub fn active_rooms(&self) -> usize {
        self.rooms.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Total number of active WebSocket connections across all rooms.
    pub fn active_connections(&self) -> usize {
        self.total_connections.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sender_excluded_room_isolated_and_cleaned_up() {
        let hub = Arc::new(RoomHub::new());
        let mut a1 = hub.try_join("room-a", 10, 100, 8).unwrap();
        let mut a2 = hub.try_join("room-a", 10, 100, 8).unwrap();
        let mut b1 = hub.try_join("room-b", 10, 100, 8).unwrap();

        assert_eq!(hub.active_rooms(), 2);
        assert_eq!(hub.active_connections(), 3);

        let delivered = hub.broadcast(
            "room-a",
            a1.conn_id,
            OpaqueFrame::Binary(Bytes::from_static(b"cipher")),
        );
        assert_eq!(delivered, 1);

        assert!(a1.rx.try_recv().is_err());
        assert!(b1.rx.try_recv().is_err());
        match a2.rx.try_recv().unwrap() {
            OpaqueFrame::Binary(payload) => assert_eq!(&payload[..], b"cipher"),
            OpaqueFrame::Text(_) => panic!("expected binary frame"),
        }

        drop(a1);
        drop(a2);
        assert_eq!(hub.active_rooms(), 1);
        assert_eq!(hub.active_connections(), 1);

        drop(b1);
        assert_eq!(hub.active_rooms(), 0);
        assert_eq!(hub.active_connections(), 0);
    }

    #[test]
    fn enforces_room_and_global_limits() {
        let hub = Arc::new(RoomHub::new());
        let _p1 = hub.try_join("room-a", 1, 2, 4).unwrap();
        assert_eq!(
            hub.try_join("room-a", 1, 2, 4).err(),
            Some(JoinError::RoomFull)
        );

        let _p2 = hub.try_join("room-b", 2, 2, 4).unwrap();
        assert_eq!(
            hub.try_join("room-c", 2, 2, 4).err(),
            Some(JoinError::ServerFull)
        );
    }
}
