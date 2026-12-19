//! Shared client of the Dronte bridge for the «Base de datos» panel.
//!
//! The app owns the real `LinkService`; it mirrors its live state in [`DronteShared`] (the running
//! service, `dronte_present`, the connection linked to the project and the resolved Dronte exe).
//! The panel talks to Dronte through [`DronteBackend`], always on demand: a request per open /
//! «Refrescar» / click, never a timer or a probe.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dronte_link::{LinkError, LinkService, Mention, MentionCard, SchemaConnection};

/// Live state shared between the app's Dronte bridge and the panel.
#[derive(Clone, Default)]
pub struct DronteShared {
    inner: Arc<SharedInner>,
}

#[derive(Default)]
struct SharedInner {
    service: Mutex<Option<Arc<LinkService>>>,
    present: AtomicBool,
    linked: Mutex<Option<String>>,
    exe: Mutex<Option<PathBuf>>,
}

impl gpui::Global for DronteShared {}

impl DronteShared {
    /// The running link service (`None` while «Conexión con Dronte» is off).
    pub fn set_service(&self, service: Option<Arc<LinkService>>) {
        *lock(&self.inner.service) = service;
    }

    /// Mirrors `dronte_present`.
    pub fn set_present(&self, present: bool) {
        self.inner.present.store(present, Ordering::SeqCst);
    }

    /// Alias of the connection linked to the selected project (`None` when there is no link).
    pub fn set_linked(&self, alias: Option<String>) {
        *lock(&self.inner.linked) = alias
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty());
    }

    /// Resolved executable of Dronte, when known.
    pub fn set_exe(&self, path: Option<PathBuf>) {
        *lock(&self.inner.exe) = path;
    }

    pub fn service(&self) -> Option<Arc<LinkService>> {
        lock(&self.inner.service).clone()
    }

    pub fn present(&self) -> bool {
        self.inner.present.load(Ordering::SeqCst)
    }

    pub fn linked(&self) -> Option<String> {
        lock(&self.inner.linked).clone()
    }

    pub fn exe(&self) -> Option<PathBuf> {
        lock(&self.inner.exe).clone()
    }

    /// A backend over this shared state, ready for [`crate::DrontePanelProvider`].
    pub fn client(&self) -> DronteClient {
        DronteClient {
            shared: self.clone(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the panel asks of Dronte (and of the OS for «Abrir Dronte»). Implemented by
/// [`DronteClient`] in the app and by fakes in tests.
pub trait DronteBackend: Send + Sync + 'static {
    /// Whether Dronte was last seen connected.
    fn present(&self) -> bool;
    /// Alias of the connection linked to the current project, if any.
    fn linked_connection(&self) -> Option<String>;
    /// `schema_tree` → `schema` (all allowed connections, or one alias).
    fn schema_tree(&self, connection: Option<String>) -> Result<Vec<SchemaConnection>, LinkError>;
    /// `mention_query` → `mention_cards`.
    fn mention_cards(&self, mention: Mention) -> Result<Vec<MentionCard>, LinkError>;
    /// `open_in_dronte`: open `sql` in a new tab; Dronte never executes it by itself.
    fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), LinkError>;
    /// Known executable of Dronte, if any.
    fn exe_path(&self) -> Option<PathBuf>;
    /// Starts Dronte (`dronte.exe`) when the user presses «Abrir Dronte».
    fn launch(&self) -> Result<(), String>;
}

/// [`DronteBackend`] over the live app state in [`DronteShared`].
#[derive(Clone)]
pub struct DronteClient {
    shared: DronteShared,
}

impl DronteClient {
    fn service(&self) -> Result<Arc<LinkService>, LinkError> {
        self.shared.service().ok_or(LinkError::DronteAbsent)
    }
}

impl DronteBackend for DronteClient {
    fn present(&self) -> bool {
        self.shared.present()
    }

    fn linked_connection(&self) -> Option<String> {
        self.shared.linked()
    }

    fn schema_tree(&self, connection: Option<String>) -> Result<Vec<SchemaConnection>, LinkError> {
        self.service()?.schema_tree(connection)
    }

    fn mention_cards(&self, mention: Mention) -> Result<Vec<MentionCard>, LinkError> {
        self.service()?.mention_cards(mention)
    }

    fn open_in_dronte(&self, sql: &str, connection: Option<String>) -> Result<(), LinkError> {
        self.service()?.open_in_dronte(sql, connection)
    }

    fn exe_path(&self) -> Option<PathBuf> {
        self.shared.exe()
    }

    fn launch(&self) -> Result<(), String> {
        let Some(path) = self.exe_path() else {
            return Err("No se encontró dronte.exe. Indica la ruta en Ajustes.".to_string());
        };
        launch_exe(&path).map_err(|e| format!("No se pudo abrir Dronte: {e}"))
    }
}

/// Spawns `path` detached (the child keeps running after Selachi).
pub fn launch_exe(path: &Path) -> std::io::Result<()> {
    std::process::Command::new(path).spawn().map(|_| ())
}
