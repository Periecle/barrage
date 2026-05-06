//! HTTP/2 Flow Control management.

use crate::h1::conn::ConnError;
use barrage_core::{BarrageError, ErrorCategory};

pub const WINDOW_UPDATE_MAX: i64 = 2_147_483_647; // 2^31 - 1
pub const WINDOW_LOW: i32 = 65535; // Example threshold to send window update

#[derive(Debug, Clone)]
pub struct FlowControl {
    recv: i32,
    send: i32,
    initial_send: i32,
}

impl FlowControl {
    pub fn new(initial_window_size: i32) -> Self {
        Self {
            recv: initial_window_size,
            send: initial_window_size,
            initial_send: initial_window_size,
        }
    }

    pub fn recv_window(&self) -> i32 {
        self.recv
    }

    pub fn send_window(&self) -> i32 {
        self.send
    }

    pub fn consume_recv_window(&mut self, size: i32) -> Result<(), ConnError> {
        if size < 0 {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("negative window consumption".into()),
            });
        }
        self.recv = self.recv.saturating_sub(size);
        Ok(())
    }

    pub fn consume_send_window(&mut self, size: i32) {
        self.send -= size;
    }

    pub fn add_recv_window(&mut self, increment: i32) -> Result<(), ConnError> {
        let new_window = self.recv as i64 + increment as i64;
        if new_window > WINDOW_UPDATE_MAX {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("flow control window exceeded".into()),
            });
        }
        self.recv = new_window as i32;
        Ok(())
    }

    pub fn add_send_window(&mut self, increment: i32) -> Result<(), ConnError> {
        let new_window = self.send as i64 + increment as i64;
        if new_window > WINDOW_UPDATE_MAX {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime("flow control window exceeded".into()),
            });
        }
        self.send = new_window as i32;
        Ok(())
    }

    pub fn update_initial_send_window(&mut self, new_initial_window: i32) -> Result<(), ConnError> {
        let diff = new_initial_window as i64 - self.initial_send as i64;
        let new_window = self.send as i64 + diff;

        if new_window > WINDOW_UPDATE_MAX {
            return Err(ConnError {
                category: ErrorCategory::Protocol,
                source: BarrageError::Runtime(
                    "flow control window exceeded when updating initial window".into(),
                ),
            });
        }

        self.send = new_window as i32;
        self.initial_send = new_initial_window;
        Ok(())
    }
}
