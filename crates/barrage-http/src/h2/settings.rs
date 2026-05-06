//! HTTP/2 Settings management.
//! Based on RFC 7540, Section 6.5.

pub const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
pub const SETTINGS_ENABLE_PUSH: u16 = 0x2;
pub const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
pub const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

pub const DEFAULT_INITIAL_WINDOW_SIZE: u32 = 65_535;
pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16_384;
pub const DEFAULT_HEADER_TABLE_SIZE: u32 = 4_096;

#[derive(Debug, Clone, Copy)]
pub struct LocalSettings {
    pub header_table_size: u32,
    pub enable_push: u32,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
}

impl Default for LocalSettings {
    fn default() -> Self {
        Self {
            header_table_size: DEFAULT_HEADER_TABLE_SIZE,
            enable_push: 0,                   // Client side disables push in barrage
            max_concurrent_streams: u32::MAX, // Unlimited by default until set by server
            initial_window_size: DEFAULT_INITIAL_WINDOW_SIZE,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            max_header_list_size: u32::MAX,
        }
    }
}

impl LocalSettings {
    pub fn to_vec(&self) -> Vec<(u16, u32)> {
        vec![
            (SETTINGS_HEADER_TABLE_SIZE, self.header_table_size),
            (SETTINGS_ENABLE_PUSH, self.enable_push),
            (SETTINGS_INITIAL_WINDOW_SIZE, self.initial_window_size),
            (SETTINGS_MAX_FRAME_SIZE, self.max_frame_size),
        ]
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSettings {
    pub header_table_size: u32,
    pub enable_push: u32,
    pub max_concurrent_streams: u32,
    pub initial_window_size: u32,
    pub max_frame_size: u32,
    pub max_header_list_size: u32,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            header_table_size: DEFAULT_HEADER_TABLE_SIZE,
            enable_push: 1, // Default from RFC
            max_concurrent_streams: u32::MAX,
            initial_window_size: DEFAULT_INITIAL_WINDOW_SIZE,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
            max_header_list_size: u32::MAX,
        }
    }
}

impl ServerSettings {
    pub fn apply(&mut self, settings: &[(u16, u32)]) {
        for &(id, val) in settings {
            match id {
                SETTINGS_HEADER_TABLE_SIZE => self.header_table_size = val,
                SETTINGS_ENABLE_PUSH => self.enable_push = val,
                SETTINGS_MAX_CONCURRENT_STREAMS => self.max_concurrent_streams = val,
                SETTINGS_INITIAL_WINDOW_SIZE => self.initial_window_size = val,
                SETTINGS_MAX_FRAME_SIZE => self.max_frame_size = val,
                SETTINGS_MAX_HEADER_LIST_SIZE => self.max_header_list_size = val,
                _ => {} // Ignore unknown settings
            }
        }
    }
}
