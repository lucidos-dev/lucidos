//! The serving gateway's device directory (ADRs 0825 and 0916).

use crate::core::{base_path::gateway_port, devices::DeviceStore};
use crate::engine::event_bus::{BusEvent, EventEmitter, SystemEvent};
use chrono::{DateTime, Utc};
use reqwest::{header, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

const DIRECTORY_PATH: &str = "/~/api/v1/auth/device-directory";
const DEVICE_NAMES_PATH: &str = "/~/api/v1/auth/device-names";
const IMPORT_PATH: &str = "/~/api/v1/auth/device-names/import";

const GATEWAY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

static GATEWAY_PORT: OnceLock<String> = OnceLock::new();

/// Record the serving gateway before the engine starts any push producers.
/// An embedded engine or a test does not adopt its parent's gateway by accident.
pub fn configure_from_launch_env() {
    if let Some(port) = gateway_port() {
        let _ = GATEWAY_PORT.set(port);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    Passkey,
    DesktopKey,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Access {
    PairedHere {
        paired_at: DateTime<Utc>,
        last_seen_at: DateTime<Utc>,
        stale: bool,
    },
    Relayed {
        pairing_id: String,
        pairing_label: String,
        native_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        paired_at: Option<DateTime<Utc>>,
        last_seen_at: DateTime<Utc>,
        stale: bool,
    },
}

impl Access {
    pub fn timestamps(&self) -> (Option<DateTime<Utc>>, DateTime<Utc>) {
        match self {
            Self::PairedHere {
                paired_at,
                last_seen_at,
                ..
            } => (Some(*paired_at), *last_seen_at),
            Self::Relayed {
                paired_at,
                last_seen_at,
                ..
            } => (*paired_at, *last_seen_at),
        }
    }

    pub fn stale(&self) -> bool {
        match self {
            Self::PairedHere { stale, .. } | Self::Relayed { stale, .. } => *stale,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum Tombstone {
    PairedHere { id: String },
    Relayed { id: String },
    PairingForgotten { pairing_id: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct DeviceAccess {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub access: Option<Access>,
    pub approval: Option<Approval>,
    pub home_gateway_id: Option<String>,
}

// The gateway is a separate build. Keep the private response envelopes in step
// with device_names_api.rs; a legacy answer is names, not revocation evidence.
#[derive(Deserialize)]
struct DirectoryBody {
    version: String,
    devices: Vec<DeviceAccess>,
    tombstones: BTreeSet<Tombstone>,
}

#[derive(Deserialize)]
struct NamesBody {
    devices: Vec<NameEntry>,
}

#[derive(Deserialize)]
struct NameEntry {
    id: String,
    name: Option<String>,
    label: Option<String>,
}

impl From<NameEntry> for DeviceAccess {
    fn from(entry: NameEntry) -> Self {
        Self {
            id: entry.id,
            name: entry.name,
            label: entry.label,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceDirectory {
    devices: BTreeMap<String, DeviceAccess>,
    tombstones: BTreeSet<Tombstone>,
    etag: Option<header::HeaderValue>,
    answered: bool,
}

impl DeviceDirectory {
    fn new(devices: Vec<DeviceAccess>) -> Self {
        Self {
            devices: devices.into_iter().map(|d| (d.id.clone(), d)).collect(),
            answered: true,
            ..Self::default()
        }
    }

    fn from_body(body: DirectoryBody, etag: Option<&header::HeaderValue>) -> Result<Self, String> {
        let version = header::HeaderValue::from_str(&body.version).map_err(|e| e.to_string())?;
        if !body.version.starts_with('"')
            || !body.version.ends_with('"')
            || body.version.len() < 2
            || etag.is_some_and(|etag| *etag != version)
        {
            return Err("invalid device directory ETag".into());
        }
        Ok(Self {
            tombstones: body.tombstones,
            etag: Some(version),
            ..Self::new(body.devices)
        })
    }

    pub fn authoritative(&self) -> bool {
        self.etag.is_some()
    }

    pub fn confirmed_legacy(&self) -> bool {
        self.answered && !self.authoritative()
    }

    pub fn devices(&self) -> impl Iterator<Item = &DeviceAccess> {
        self.devices.values()
    }

    pub fn of(&self, device_id: &str) -> Option<&DeviceAccess> {
        self.devices.get(device_id)
    }

    pub fn revoked(&self, device_id: &str) -> bool {
        self.tombstones.iter().any(|t| match t {
            Tombstone::PairedHere { id } | Tombstone::Relayed { id } => id == device_id,
            Tombstone::PairingForgotten { pairing_id } => device_id
                .strip_prefix(pairing_id)
                .is_some_and(|suffix| suffix.starts_with(':')),
        })
    }

    pub(crate) fn tombstones(&self) -> impl Iterator<Item = &Tombstone> {
        self.tombstones.iter()
    }

    pub fn names_only(&self) -> Self {
        let mut names = Self::new(
            self.devices()
                .map(|d| DeviceAccess {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    label: d.label.clone(),
                    ..DeviceAccess::default()
                })
                .collect(),
        );
        names.answered = false;
        names
    }

    pub fn name_of(&self, device_id: &str) -> Option<&str> {
        self.of(device_id).and_then(|d| d.name.as_deref())
    }

    pub fn label_of(&self, device_id: &str) -> Option<&str> {
        self.of(device_id).and_then(|d| d.label.as_deref())
    }

    /// INVARIANT: Devices the gateway names or labels. A one-off device is never one.
    pub fn identified_ids(&self) -> Vec<String> {
        self.devices()
            .filter(|d| d.access.is_some() || d.name.is_some() || d.label.is_some())
            .map(|d| d.id.clone())
            .collect()
    }

    /// INVARIANT: The devices whose typed name differs between the two lists. A label
    /// change, or a new device with no name, is no rename. A named device that
    /// left the list reads as a cleared name.
    fn renamed_since<'a>(
        &'a self,
        earlier: &'a Self,
    ) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
        let ids: BTreeSet<_> = earlier.devices.keys().chain(self.devices.keys()).collect();
        ids.into_iter().filter_map(|id| {
            let name = self.name_of(id);
            (earlier.name_of(id) != name).then_some((id.as_str(), name))
        })
    }

    fn access_changed_since(&self, earlier: &Self) -> bool {
        fn facts(
            d: Option<&DeviceAccess>,
        ) -> (
            Option<&Access>,
            Option<Approval>,
            Option<&str>,
            Option<&str>,
        ) {
            d.map(|d| {
                (
                    d.access.as_ref(),
                    d.approval,
                    d.home_gateway_id.as_deref(),
                    d.label.as_deref(),
                )
            })
            .unwrap_or_default()
        }
        self.authoritative() != earlier.authoritative()
            || self.tombstones != earlier.tombstones
            || self
                .devices
                .keys()
                .chain(earlier.devices.keys())
                .any(|id| facts(self.of(id)) != facts(earlier.of(id)))
    }
}

#[derive(Default)]
struct Cache {
    snapshot: RwLock<Arc<DeviceDirectory>>,
    // The ETag is opaque: serialize refreshes so an earlier response cannot
    // overwrite revocation evidence already returned by a later refresh.
    update: tokio::sync::Mutex<()>,
}

#[cfg(not(test))]
fn cache() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(Cache::default)
}

#[cfg(test)]
fn cache() -> &'static Cache {
    thread_local! {
        static CACHE: &'static Cache = Box::leak(Box::default());
    }
    CACHE.with(|cache| *cache)
}

impl Cache {
    fn current(&self) -> Arc<DeviceDirectory> {
        self.snapshot
            .read()
            .map(|s| Arc::clone(&s))
            .unwrap_or_default()
    }

    fn install(&self, snapshot: DeviceDirectory) -> Arc<DeviceDirectory> {
        let snapshot = Arc::new(snapshot);
        if let Ok(mut held) = self.snapshot.write() {
            *held = Arc::clone(&snapshot);
        }
        snapshot
    }
}

pub fn current() -> Arc<DeviceDirectory> {
    #[cfg(feature = "test-support")]
    if let Ok(directory) = TEST_DIRECTORY.try_with(Arc::clone) {
        return directory;
    }
    cache().current()
}

#[cfg(feature = "test-support")]
tokio::task_local! {
    static TEST_DIRECTORY: Arc<DeviceDirectory>;
}

#[cfg(feature = "test-support")]
pub async fn with_test_directory<T>(
    directory: DeviceDirectory,
    test: impl std::future::Future<Output = T>,
) -> T {
    TEST_DIRECTORY.scope(Arc::new(directory), test).await
}

pub fn configured() -> bool {
    GATEWAY_PORT.get().is_some()
}

/// A legacy names response is enough for names, but never proves access or revocation.
pub fn known() -> Option<Arc<DeviceDirectory>> {
    let snapshot = current();
    (!configured() || snapshot.answered).then_some(snapshot)
}

/// Retry boot reconciliation independently of old name imports. Boot, signals
/// and request-time reads install and announce through the same refresh path,
/// including a first answer after the engine already started serving.
pub fn enable(pool: PgPool, event_bus: impl EventEmitter + Clone + 'static) {
    if !configured() {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let boot_pool = pool.clone();
    let boot_bus = event_bus.clone();
    handle.spawn(async move {
        retry("read the device directory", || {
            refresh(&boot_pool, &boot_bus)
        })
        .await;
    });
    handle.spawn(async move {
        if retry("hand over the held device names", || import_held(&pool)).await > 0
            || known().is_none()
        {
            retry("read the imported names", || refresh(&pool, &event_bus)).await;
        }
        DeviceStore::carry_names_over(&pool, &event_bus).await;
    });
}

async fn retry<T, F, Fut>(what: &str, mut attempt: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    let mut wait = Duration::from_secs(1);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(e) => log_legacy!(
                "[Devices] could not {what} through the gateway, retrying in {}s: {e}",
                wait.as_secs()
            ),
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(MAX_RETRY_WAIT);
    }
}

/// Revalidate once. Failure never authorizes push or forgetting a record.
pub async fn refresh(
    pool: &PgPool,
    bus: &(impl EventEmitter + ?Sized),
) -> Result<Arc<DeviceDirectory>, String> {
    if !configured() {
        return Ok(current());
    }
    cache().refresh_at(pool, bus, &client()?, &origin()?).await
}

impl Cache {
    async fn refresh_at(
        &self,
        pool: &PgPool,
        bus: &(impl EventEmitter + ?Sized),
        client: &reqwest::Client,
        origin: &str,
    ) -> Result<Arc<DeviceDirectory>, String> {
        let _update = tokio::time::timeout(GATEWAY_TIMEOUT, self.update.lock())
            .await
            .map_err(|_| "timed out waiting for a device directory refresh")?;
        let earlier = self.current();
        let next = fetch_directory(client, origin, &earlier).await?;
        let snapshot = next.as_ref().unwrap_or(&earlier);
        DeviceStore::purge_revoked_push(pool, bus, snapshot)
            .await
            .map_err(|e| e.to_string())?;
        let Some(next) = next else { return Ok(earlier) };
        let next = self.install(next);
        for (id, name) in next.renamed_since(&earlier) {
            bus.emit_or_log(
                BusEvent::System(SystemEvent::DeviceRenamed {
                    device_id: id.to_owned(),
                    name: name.map(str::to_owned),
                    actor: None,
                }),
                "[Devices] DeviceRenamed",
            )
            .await;
        }
        if next.access_changed_since(&earlier) {
            bus.emit_or_log(
                BusEvent::System(SystemEvent::DeviceAccessChanged),
                "[Devices] DeviceAccessChanged",
            )
            .await;
        }
        Ok(next)
    }
}

async fn fetch_directory(
    client: &reqwest::Client,
    origin: &str,
    earlier: &DeviceDirectory,
) -> Result<Option<DeviceDirectory>, String> {
    let mut request = client.get(format!("{origin}{DIRECTORY_PATH}"));
    if let Some(etag) = &earlier.etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    // Older gateways can serve the picker HTML for an unknown sigil route.
    // Only the names alias is useful in that case; HTML is never evidence.
    let picker_shell = status == StatusCode::OK
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            == Some("text/html");
    if !earlier.authoritative()
        && (picker_shell
            || matches!(
                status,
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ))
    {
        let response = client
            .get(format!("{origin}{DEVICE_NAMES_PATH}"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let body: serde_json::Value = response
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        if body.get("version").is_some() || body.get("tombstones").is_some() {
            return Err(
                "the gateway supports device directories but its directory route failed".into(),
            );
        }
        let body: NamesBody = serde_json::from_value(body).map_err(|e| e.to_string())?;
        return Ok(Some(DeviceDirectory::new(
            body.devices.into_iter().map(DeviceAccess::from).collect(),
        )));
    }
    match status {
        StatusCode::NOT_MODIFIED if earlier.authoritative() => {
            if response
                .headers()
                .get(header::ETAG)
                .is_some_and(|tag| Some(tag) != earlier.etag.as_ref())
            {
                return Err(
                    "the gateway returned 304 with a different device directory ETag".into(),
                );
            }
            Ok(None)
        }
        StatusCode::OK => {
            let etag = response.headers().get(header::ETAG).cloned();
            let body = response.json().await.map_err(|e| e.to_string())?;
            DeviceDirectory::from_body(body, etag.as_ref()).map(Some)
        }
        status => Err(format!("device directory returned HTTP {status}")),
    }
}

/// INVARIANT: Rename only updates the returned name. A mutation response is
/// not an independent refresh and cannot replace the ETag or tombstones.
pub async fn rename(device_id: &str, name: Option<&str>) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    if !configured() {
        name_for_test(device_id, name);
        return Ok(());
    }
    let cache = cache();
    let _update = cache.update.lock().await;
    let response = client()?
        .put(format!(
            "{}/~/api/v1/auth/devices/{}/name",
            origin()?,
            urlencoding::encode(device_id)
        ))
        .json(&serde_json::json!({ "name": name }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = response.text().await.unwrap_or_default();
        return Err(format!(
            "the gateway refused the rename ({status}): {detail}"
        ));
    }
    let body: NamesBody = response.json().await.map_err(|e| e.to_string())?;
    let mut snapshot = (*cache.current()).clone();
    let name = body
        .devices
        .into_iter()
        .find(|d| d.id == device_id)
        .and_then(|d| d.name);
    snapshot
        .devices
        .entry(device_id.to_owned())
        .or_insert_with(|| DeviceAccess {
            id: device_id.to_owned(),
            ..DeviceAccess::default()
        })
        .name = name;
    cache.install(snapshot);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct HeldDeviceName {
    pub device_id: String,
    pub name: Option<String>,
    pub pairing_label: Option<String>,
}

pub async fn held_names(pool: &PgPool) -> Result<Vec<HeldDeviceName>, sqlx::Error> {
    sqlx::query_as(
        "SELECT device_id, name, pairing_label FROM device_name_imports ORDER BY device_id",
    )
    .fetch_all(pool)
    .await
}

/// INVARIANT: Send the names the migration held back to the gateway. Delete each
/// row only once the gateway has accepted the batch. Returns the count sent.
pub async fn import_held(pool: &PgPool) -> Result<usize, String> {
    let held = held_names(pool).await.map_err(|e| e.to_string())?;
    if held.is_empty() {
        return Ok(0);
    }
    let response = client()?
        .post(format!("{}{IMPORT_PATH}", origin()?))
        .json(&serde_json::json!({ "devices": held }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let ids: Vec<&str> = held.iter().map(|h| h.device_id.as_str()).collect();
    sqlx::query("DELETE FROM device_name_imports WHERE device_id = ANY($1)")
        .bind(&ids)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    log_legacy!(
        "[Devices] handed {} device name(s) to the gateway",
        held.len()
    );
    Ok(held.len())
}

fn origin() -> Result<String, String> {
    GATEWAY_PORT
        .get()
        .map(lucidos_local_token::client::origin)
        .ok_or_else(|| "this engine runs without a gateway".to_string())
}

fn client() -> Result<reqwest::Client, String> {
    crate::gateway_auth::client_builder()
        .timeout(GATEWAY_TIMEOUT)
        .build()
        .map_err(|e| format!("could not build a gateway client: {e}"))
}

/// INVARIANT: Tests share one process-wide list. A seed adds or replaces one
/// device and leaves every other test's devices alone.
#[cfg(any(test, feature = "test-support"))]
pub fn seed_for_test(device_id: &str, name: Option<&str>, label: Option<&str>) {
    let mut held = cache().snapshot.write().expect("the device list lock");
    let mut directory = (**held).clone();
    let device = directory
        .devices
        .entry(device_id.to_owned())
        .or_insert_with(|| DeviceAccess {
            id: device_id.to_owned(),
            ..DeviceAccess::default()
        });
    device.name = name.map(str::to_owned);
    device.label = label.map(str::to_owned);
    *held = Arc::new(directory);
}

/// INVARIANT: A test engine has no gateway, so a rename lands in the shared
/// list, keeping the device's label.
#[cfg(any(test, feature = "test-support"))]
fn name_for_test(device_id: &str, name: Option<&str>) {
    let label = current().label_of(device_id).map(str::to_string);
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    seed_for_test(device_id, name, label.as_deref());
}

#[cfg(any(test, feature = "test-support"))]
pub fn directory_for_test(value: serde_json::Value) -> DeviceDirectory {
    DeviceDirectory::from_body(serde_json::from_value(value).unwrap(), None).unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub fn legacy_directory_for_test() -> DeviceDirectory {
    DeviceDirectory::new(Vec::new())
}

#[cfg(test)]
pub(crate) fn install_test_directory(snapshot: DeviceDirectory) {
    cache().install(snapshot);
}

#[cfg(test)]
#[path = "gateway_devices_tests.rs"]
mod tests;
