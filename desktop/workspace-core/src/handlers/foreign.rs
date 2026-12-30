//! xdg-foreign: windows that belong to the window of another program.

use smithay::reexports::wayland_protocols::xdg::foreign::zv2::server::{
    zxdg_exported_v2::ZxdgExportedV2,
    zxdg_exporter_v2::{self, ZxdgExporterV2},
    zxdg_imported_v2::{self, ZxdgImportedV2},
    zxdg_importer_v2::ZxdgImporterV2,
};
use smithay::reexports::wayland_server::{
    backend::ClientId, delegate_dispatch, delegate_global_dispatch, Client, DataInit, Dispatch,
    DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::{get_role, with_states};
use smithay::wayland::shell::xdg::XDG_TOPLEVEL_ROLE;
use smithay::wayland::xdg_foreign::{
    XdgExportedUserData, XdgForeignHandler, XdgForeignState, XdgImportedUserData,
};

use crate::state::{layer_shell_visible, WorkspaceCore};

/// An app hands the name of its window to a portal, and the portal's window names it as its
/// parent: it floats above the app, on the same screen.
impl XdgForeignHandler for WorkspaceCore {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

// The parts of `smithay::delegate_xdg_foreign!` that can stay as they are. Smithay 0.7 waits
// for itself for ever if a window names itself as its parent, and it exports surfaces that
// have no window. So the two requests that lead there are looked at here first.
delegate_global_dispatch!(WorkspaceCore: [ZxdgExporterV2: ()] => XdgForeignState);
delegate_dispatch!(WorkspaceCore: [ZxdgImporterV2: ()] => XdgForeignState);
delegate_dispatch!(WorkspaceCore: [ZxdgExportedV2: XdgExportedUserData] => XdgForeignState);

/// Marks a surface whose name was given to other programs.
struct Exported;

impl Dispatch<ZxdgExporterV2, ()> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        exporter: &ZxdgExporterV2,
        request: zxdg_exporter_v2::Request,
        data: &(),
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_exporter_v2::Request::ExportToplevel { surface, .. } = &request {
            if get_role(surface) != Some(XDG_TOPLEVEL_ROLE) {
                // Whoever uses the name of such a surface as a parent would be cut off,
                // and that is the portal, not the app.
                exporter.post_error(
                    zxdg_exporter_v2::Error::InvalidSurface,
                    "only a toplevel can be exported",
                );
                return;
            }
            with_states(surface, |states| {
                states.data_map.insert_if_missing_threadsafe(|| Exported);
            });
        }
        <XdgForeignState as Dispatch<ZxdgExporterV2, (), Self>>::request(
            state, client, exporter, request, data, dh, data_init,
        );
    }
}

impl GlobalDispatch<ZxdgImporterV2, ()> for WorkspaceCore {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZxdgImporterV2>,
        data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        <XdgForeignState as GlobalDispatch<ZxdgImporterV2, (), Self>>::bind(
            state, dh, client, resource, data, data_init,
        );
    }

    /// The portals import, and they run outside of a sandbox.
    fn can_view(client: Client, _: &()) -> bool {
        layer_shell_visible(&client)
    }
}

impl Dispatch<ZxdgImportedV2, XdgImportedUserData> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        imported: &ZxdgImportedV2,
        request: zxdg_imported_v2::Request,
        data: &XdgImportedUserData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_imported_v2::Request::SetParentOf { surface: child } = &request {
            // A window that is its own parent was exported, so this also covers that. The
            // windows of the portals never are.
            let exported = with_states(child, |states| states.data_map.get::<Exported>().is_some());
            if exported {
                return;
            }
        }
        <XdgForeignState as Dispatch<ZxdgImportedV2, XdgImportedUserData, Self>>::request(
            state, client, imported, request, data, dh, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        imported: &ZxdgImportedV2,
        data: &XdgImportedUserData,
    ) {
        <XdgForeignState as Dispatch<ZxdgImportedV2, XdgImportedUserData, Self>>::destroyed(
            state, client, imported, data,
        );
    }
}
