//! The SSH bridge. The desktop half (the hub, importing pages, pushing
//! saved feedback, recovery) builds everywhere; the half that runs on the
//! remote host (relay, save, submit) is Unix only.

pub mod bridge;
pub mod bridge_import;
pub mod bridge_push;
pub mod bridge_recover;
#[cfg(unix)]
pub mod bridge_relay;
#[cfg(unix)]
pub mod bridge_save;
pub mod bridge_serve;
#[cfg(unix)]
pub mod bridge_submit;
pub mod conn;
