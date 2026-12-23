//! Plugin architecture (foundation / roadmap).
//!
//! Groove is designed so that most behaviour can be customised without code
//! changes (see [`crate::config`]). For deeper customisation, this module defines
//! the extension points a future plugin host will expose. It is intentionally a
//! lightweight scaffold today: no dynamic loading is performed yet, but the
//! contracts below are the ones the runtime will use.

use std::collections::HashMap;

/// Where a plugin may hook into the player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionPoint {
    /// Add or replace entries in the sidebar navigation.
    Navigation,
    /// Provide a custom theme / accent palette.
    Theme,
    /// Contribute a full content view (e.g. lyrics page, visualiser).
    View,
    /// Add buttons to the transport row.
    Controls,
    /// Handle audio processing or metadata enrichment.
    AudioPipeline,
    /// Render album art in a different style.
    AlbumArt,
}

/// Static metadata every plugin exposes.
#[derive(Clone, Debug)]
pub struct PluginMeta {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub extension_points: Vec<ExtensionPoint>,
}

/// The contract plugins implement. Methods are intentionally simple and
/// data-oriented so the host can remain in control of layout and borrowing.
pub trait Plugin {
    fn meta(&self) -> &PluginMeta;
    /// Called once when the plugin is enabled at startup.
    fn on_load(&mut self) {}
    /// Called when the plugin is disabled or the app exits.
    fn on_unload(&mut self) {}
}

/// Registry of loaded plugins, keyed by plugin id.
#[derive(Default)]
pub struct PluginRegistry {
    plugins: HashMap<String, Box<dyn Plugin>>,
    /// Ids the user enabled in config but which failed to load.
    pub failed: Vec<String>,
}

impl PluginRegistry {
    pub fn new() -> Self { Self::default() }

    pub fn register(&mut self, plugin: Box<dyn Plugin>) {
        let id = plugin.meta().id.clone();
        self.plugins.insert(id, plugin);
    }

    pub fn get(&self, id: &str) -> Option<&dyn Plugin> {
        self.plugins.get(id).map(|p| p.as_ref())
    }

    pub fn list(&self) -> Vec<&PluginMeta> {
        self.plugins.values().map(|p| p.meta()).collect()
    }

    pub fn loaded_count(&self) -> usize { self.plugins.len() }

    /// Which extension points are currently covered by loaded plugins.
    pub fn active_extension_points(&self) -> Vec<ExtensionPoint> {
        let mut out = Vec::new();
        for p in self.plugins.values() {
            for ep in &p.meta().extension_points {
                if !out.contains(ep) { out.push(*ep); }
            }
        }
        out
    }
}

/// Roadmap for making the above runtime:
/// 1. Plugin manifest (`plugin.toml`) describing id, entry, extension points.
/// 2. Discovery over `config.plugins.search_paths`.
/// 3. Stable ABI or WASM runtime for third-party plugins.
/// 4. Host callbacks for registering custom nav items / views / controls.
/// 5. Sandboxing + permission prompts per extension point.
pub const ROADMAP: &str = "manifest -> discovery -> WASM/ABI host -> host callbacks -> sandbox";
