//! Typed resource token for a private table handle.
//!
//! The token crosses the host boundary as `resource<lua.table>`. Its physical
//! VM carrier is the existing resource handle, validated by arena, type, and
//! key. It does not store table fields and is not a GC root.

use vm::ResourceTypeKey;
use vm::host_extension::HostResourceType;
use vm::resource::HostResource;

use super::handle::{TableRef, UserdataRef};

#[cfg(test)]
use std::{
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
#[cfg(test)]
use vm::resource::{CloseProgress, ResourceCloseReason, ResourceResult};

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableCloseEvent {
    Begin {
        table: TableRef,
        reason: ResourceCloseReason,
    },
    Poll {
        table: TableRef,
    },
}

#[cfg(test)]
pub(crate) type TableCloseProbe = Arc<Mutex<Vec<TableCloseEvent>>>;

/// Public object capability for one private table node.
#[derive(Debug)]
pub struct LuaTableResource {
    table: TableRef,
    #[cfg(test)]
    close_probe: Option<TableCloseProbe>,
}

impl LuaTableResource {
    pub(super) fn new(table: TableRef) -> Self {
        Self {
            table,
            #[cfg(test)]
            close_probe: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn arm_close_probe(&mut self) -> Option<TableCloseProbe> {
        if self.close_probe.is_some() {
            return None;
        }
        let probe = TableCloseProbe::default();
        self.close_probe = Some(Arc::clone(&probe));
        Some(probe)
    }

    /// The private handle stored in this token.
    pub fn table(&self) -> TableRef {
        self.table
    }

    /// Catalog key used by `typed_resource_with_key`.
    pub fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(Self::KEY).expect("lua.table is a valid resource key")
    }
}

impl HostResource for LuaTableResource {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }

    #[cfg(test)]
    fn begin_close(&mut self, reason: ResourceCloseReason) -> ResourceResult<CloseProgress> {
        if let Some(probe) = &self.close_probe {
            probe.lock().unwrap().push(TableCloseEvent::Begin {
                table: self.table,
                reason,
            });
        }
        Ok(CloseProgress::Ready)
    }

    #[cfg(test)]
    fn poll_close(&mut self, _: &mut Context<'_>) -> Poll<ResourceResult<()>> {
        if let Some(probe) = &self.close_probe {
            probe
                .lock()
                .unwrap()
                .push(TableCloseEvent::Poll { table: self.table });
        }
        Poll::Ready(Ok(()))
    }
}

impl HostResourceType for LuaTableResource {
    const KEY: &'static str = "lua.table";
    const DESCRIPTION: &'static str = "Lua table";
}

/// Public object capability for one private typed userdata node.
///
/// This is a separate concrete resource type and catalog key from
/// [`LuaTableResource`]. A table token is not accepted for a userdata slot.
/// The payload carries the exact Lua domain, kind, slot, and generation that
/// the heap bound. A same-type token for another userdata has the same key but
/// a different payload, so the checked borrow rejects it.
///
/// It uses the default synchronous close, which returns
/// [`CloseProgress::Ready`](vm::resource::CloseProgress). No path of this type
/// starts an asynchronous close.
#[derive(Debug)]
pub struct LuaUserdataResource {
    userdata: UserdataRef,
}

impl LuaUserdataResource {
    pub(crate) fn new(userdata: UserdataRef) -> Self {
        Self { userdata }
    }

    /// The exact private handle stored in this token.
    pub fn userdata(&self) -> UserdataRef {
        self.userdata
    }

    /// Catalog key used by `typed_resource_with_key`.
    pub fn key() -> ResourceTypeKey {
        ResourceTypeKey::new(Self::KEY).expect("lua.userdata is a valid resource key")
    }
}

impl HostResource for LuaUserdataResource {
    fn resource_type_key() -> Option<ResourceTypeKey> {
        Some(Self::key())
    }
}

impl HostResourceType for LuaUserdataResource {
    const KEY: &'static str = "lua.userdata";
    const DESCRIPTION: &'static str = "Lua userdata";
}
