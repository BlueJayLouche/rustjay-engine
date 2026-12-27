//! # Syphon Input (macOS)
//!
//! GPU texture sharing input for macOS using Syphon framework.

/// Information about a Syphon server
pub use syphon_core::ServerInfo as SyphonServerInfo;

/// Syphon input receiver using syphon-wgpu integration.
///
/// Must call `initialize(device, queue)` with the application's wgpu device
/// before calling `connect()` or `try_receive_texture()`.
pub struct SyphonInputReceiver {
    /// Created lazily in `initialize()` using the main app's wgpu device.
    #[cfg(target_os = "macos")]
    inner: Option<syphon_wgpu::SyphonWgpuInput>,
    server_name: Option<String>,
    /// The UUID of the server connected to: the saved one, or the one a
    /// restarted publisher came back with.
    connected_uuid: Option<String>,
    resolution: (u32, u32),
}

impl SyphonInputReceiver {
    /// Create a new Syphon input receiver.
    /// No GPU resources are allocated here — call `initialize()` first.
    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            inner: None,
            server_name: None,
            connected_uuid: None,
            resolution: (1920, 1080),
        }
    }

    /// Check if Syphon is available on this system
    #[allow(dead_code)] // part of the Syphon input surface; not wired into the engine yet
    pub fn is_available() -> bool {
        syphon_core::is_available()
    }

    /// Initialize with the application's wgpu device and queue.
    /// Must be called before `connect()`.
    pub fn initialize(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        #[cfg(target_os = "macos")]
        {
            self.inner = Some(syphon_wgpu::SyphonWgpuInput::new(device, queue));
        }
        let _ = (device, queue); // suppress unused warnings on non-macOS
    }

    /// Connect to a Syphon server by name.
    /// Returns an error if `initialize()` has not been called.
    pub fn connect(&mut self, server_name: impl Into<String>) -> anyhow::Result<()> {
        self.connected_uuid = None;
        let server_name = server_name.into();

        if self.is_connected() {
            self.disconnect();
        }

        log::info!("[Syphon Input] Connecting to: {}", server_name);

        #[cfg(target_os = "macos")]
        {
            let inner = self.inner.as_mut().ok_or_else(|| {
                anyhow::anyhow!("SyphonInputReceiver not initialized — call initialize() first")
            })?;
            inner
                .connect(&server_name)
                .map_err(|e| anyhow::anyhow!("Failed to connect to '{}': {:?}", server_name, e))?;
        }

        self.server_name = Some(server_name);
        Ok(())
    }

    /// Connect to a Syphon server by UUID (unambiguous).
    /// Falls back to name-based matching if UUID lookup fails.
    /// Returns an error if `initialize()` has not been called.
    pub fn connect_by_uuid(
        &mut self,
        server_uuid: impl Into<String>,
        server_name: impl Into<String>,
    ) -> anyhow::Result<()> {
        let server_uuid = server_uuid.into();
        let server_name = server_name.into();

        if self.is_connected() {
            self.disconnect();
        }
        self.connected_uuid = None;

        log::info!(
            "[Syphon Input] Connecting to: {} (uuid={})",
            server_name,
            server_uuid
        );

        #[cfg(target_os = "macos")]
        {
            let inner = self.inner.as_mut().ok_or_else(|| {
                anyhow::anyhow!("SyphonInputReceiver not initialized — call initialize() first")
            })?;

            let info = syphon_core::ServerInfo {
                name: server_name.clone(),
                uuid: server_uuid.clone(),
                app_name: String::new(),
                bundle_id: String::new(),
            };

            // A Syphon UUID belongs to one *run* of a publisher, so a saved
            // layer stops matching the moment that app restarts. The name
            // survives, so fall back to it rather than losing the source,
            // but only to the one server with exactly that name.
            let mut uuid = server_uuid.clone();
            if let Err(by_uuid) = inner.connect_by_info(&info) {
                let servers = syphon_core::SyphonServerDirectory::servers();
                let found = fallback_by_name(&servers, &server_name).ok_or_else(|| {
                    anyhow::anyhow!(
                        "'{server_name}' (uuid={server_uuid}): {by_uuid:?}, and no single server goes by its name"
                    )
                })?;
                inner.connect_by_info(found).map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to connect to '{server_name}' (uuid={}): {e:?}",
                        found.uuid
                    )
                })?;
                if found.uuid != server_uuid {
                    log::info!(
                        "[Syphon Input] '{}' has a new UUID since it was saved — matched by name",
                        server_name
                    );
                }
                uuid = found.uuid.clone();
            }
            self.connected_uuid = Some(uuid);
        }

        self.server_name = Some(server_name);
        Ok(())
    }

    /// Try to receive a frame into the internal output texture.
    ///
    /// Returns `true` when a new frame was written. Access the texture with
    /// [`output_texture`](Self::output_texture).
    pub fn try_receive_texture(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> bool {
        #[cfg(target_os = "macos")]
        {
            if let Some(ref mut inner) = self.inner
                && inner.receive_texture(device, queue)
            {
                if let Some(tex) = inner.output_texture() {
                    self.resolution = (tex.width(), tex.height());
                }
                return true;
            }
        }
        let _ = (device, queue);
        false
    }

    /// The output texture, valid after [`try_receive_texture`](Self::try_receive_texture)
    /// returns `true`.
    pub fn output_texture(&self) -> Option<&wgpu::Texture> {
        #[cfg(target_os = "macos")]
        {
            self.inner.as_ref().and_then(|i| i.output_texture())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    /// Disconnect from the server
    pub fn disconnect(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if let Some(ref mut inner) = self.inner {
                inner.disconnect();
            }
        }
        self.server_name = None;
        self.connected_uuid = None;
    }

    /// The UUID of the server connected to, which a restarted publisher
    /// changes: what to look for in the directory to tell it's still there.
    pub fn connected_uuid(&self) -> Option<&str> {
        self.connected_uuid.as_deref()
    }

    /// Check if connected to a server
    pub fn is_connected(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.inner
                .as_ref()
                .map(|i| i.is_connected())
                .unwrap_or(false)
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Get current resolution
    pub fn resolution(&self) -> (u32, u32) {
        self.resolution
    }
}

impl Default for SyphonInputReceiver {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SyphonInputReceiver {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// The one listed server a saved layer falls back to when its UUID is gone (a
/// restarted publisher gets a new one): the server that goes by `name` (an
/// unnamed server goes by its app's name, as pickers list it), if exactly one
/// does. syphon-core's `connect(name)` also matched any server's app name and
/// took the first of several, which switched a layer to another app's output
/// (kovvbojAV/kovvboj#48).
pub fn fallback_by_name<'a>(
    servers: &'a [SyphonServerInfo],
    name: &str,
) -> Option<&'a SyphonServerInfo> {
    let goes_by =
        |s: &&SyphonServerInfo| s.name == name || (s.name.is_empty() && s.app_name == name);
    let mut named = servers.iter().filter(goes_by);
    let one = named.next()?;
    named.next().is_none().then_some(one)
}

/// Syphon server discovery
pub struct SyphonDiscovery;

impl SyphonDiscovery {
    /// Create a new discovery instance
    pub fn new() -> Self {
        Self
    }

    /// Discover available Syphon servers
    pub fn discover_servers(&self) -> Vec<SyphonServerInfo> {
        syphon_core::SyphonServerDirectory::servers()
    }
}

impl Default for SyphonDiscovery {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str, app: &str, uuid: &str) -> SyphonServerInfo {
        SyphonServerInfo {
            name: name.into(),
            app_name: app.into(),
            uuid: uuid.into(),
            bundle_id: String::new(),
        }
    }

    /// A layer falls back only to the one server that goes by its name: a
    /// named server by its name, an unnamed one by its app's. Not a named
    /// server by its app's name, and never one of two.
    #[test]
    fn a_saved_layer_falls_back_only_to_its_own_name() {
        let up = [server("Main", "Resolume", "u2"), server("", "VDMX", "u3")];
        let uuid = |name| fallback_by_name(&up, name).map(|s| s.uuid.clone());
        assert_eq!(uuid("Main").as_deref(), Some("u2"));
        assert_eq!(
            uuid("VDMX").as_deref(),
            Some("u3"),
            "an unnamed server by its app"
        );
        assert_eq!(uuid("").as_deref(), Some("u3"), "the one unnamed server");
        assert_eq!(uuid("Resolume"), None, "a named server by its app's name");
        let two = [server("Main", "A", "u4"), server("Main", "B", "u5")];
        assert!(
            fallback_by_name(&two, "Main").is_none(),
            "picked one of two"
        );
        let unnamed = [server("", "A", "u6"), server("", "B", "u7")];
        assert!(
            fallback_by_name(&unnamed, "").is_none(),
            "picked one of two unnamed"
        );
    }
}
