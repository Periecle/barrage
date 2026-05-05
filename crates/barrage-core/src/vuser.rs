//! Virtual-user task. Skeleton only — body is wired in step 6.

use crate::shutdown::ShutdownToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VUserId {
    pub core: u16,
    pub idx: u32,
}

/// Per-VUser context handed to `vuser_loop`.
///
/// Concrete fields (rate gate, scenario plan, http client, metrics handle) are
/// added in step 6 once the dependent crates are in place.
#[derive(Debug)]
pub struct VUserContext {
    pub id: VUserId,
    pub shutdown: ShutdownToken,
}
