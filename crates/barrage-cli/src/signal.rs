//! Signal handling.
//!
//! MVP: stub. Ctrl-C terminates the process via the runtime's default handler;
//! graceful shutdown wired through `ShutdownToken` is Phase 2 work (a libc
//! handler requires `unsafe`, which the workspace denies; the proper fix is
//! to depend on the `ctrlc` crate, deferred).

use barrage_core::ShutdownToken;

#[allow(clippy::needless_pass_by_value, clippy::unnecessary_wraps)]
pub(crate) fn install(_token: ShutdownToken) -> std::io::Result<()> {
    Ok(())
}
