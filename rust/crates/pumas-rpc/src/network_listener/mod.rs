//! Opt-in access to the model endpoint from containers and other computers
//! (ADR 0020).
//!
//! It is a listener of its own beside the loopback server, on one address the
//! owner chose, and shares nothing with that server but the handlers of the
//! routes in [`routes::EXPOSED`]. Every request needs an endpoint key of
//! ADR 0018. Traffic that can leave the computer is encrypted.
//!
//! [`NetworkEndpoint`] holds the settings, opens and closes the listener, and
//! opens it again when its address comes back.

mod accept;
mod addresses;
mod admission;
pub(crate) use admission::{IN_FLIGHT, IN_FLIGHT_PER_KEY};
mod advice;
mod batches;
mod certificate;
#[cfg(target_os = "linux")]
mod link_kind;
mod routes;
mod settings;

use crate::contract::{
    CertificateSource, Encryption, NetworkAddress, NetworkCertificate, NetworkEndpointSettings,
    NetworkEndpointSettingsInput, NetworkEndpointStatus,
};
use crate::http_transport::{ConnectionPolicy, HttpShutdownPolicy};
use crate::server::{AppState, ShutdownRequest};
use accept::{Incoming, Security};
use addresses::LocalNetworks;
use admission::Admission;
use certificate::{CheckedCertificate, Keychain, NewCertificate};
use pumas_library::access::AccessPolicy;
use pumas_library::secret_store::Secret;
use settings::{Listen, SavedSettings, Settings};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;
use tokio::task::JoinHandle;

/// How often the address is looked for.
const CHECK_EVERY: Duration = Duration::from_secs(10);
/// The largest request head: headers of a client, with room to spare.
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// How long a head may take, and an unused connection stay open.
const HEAD_WAIT: Duration = Duration::from_secs(30);

async fn read_networks() -> LocalNetworks {
    tokio::task::spawn_blocking(LocalNetworks::read)
        .await
        .expect("reading the networks does not panic")
}

/// Network access as the command line sets it, for one run.
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct NetworkFlags {
    /// Answer model requests from the network at this address of this computer
    /// (never 0.0.0.0). Every request needs an endpoint key.
    #[arg(long, value_name = "ADDRESS", requires = "network_port")]
    network_address: Option<IpAddr>,
    /// The port of --network-address. One in use is an error.
    #[arg(long, value_name = "PORT", requires = "network_address")]
    network_port: Option<u16>,
    /// "none" is plain HTTP, accepted only for a loopback address or a virtual
    /// network on this computer, such as Docker's.
    #[arg(long, value_enum, default_value = "tls", requires = "network_address")]
    network_encryption: Encryption,
    /// Another name or address clients use for this computer (repeatable).
    #[arg(long, value_name = "NAME", requires = "network_address")]
    network_host_name: Vec<String>,
    /// PEM file of the certificate to use, instead of one Pumas makes.
    #[arg(long, value_name = "FILE", requires_all = ["network_certificate_key", "network_address"])]
    network_certificate: Option<PathBuf>,
    /// PEM file of its private key, read at start and not saved.
    #[arg(long, value_name = "FILE", requires = "network_certificate")]
    network_certificate_key: Option<PathBuf>,
}

impl NetworkFlags {
    /// Whether the command line asks for network access.
    pub(crate) fn asked(&self) -> bool {
        self.network_address.is_some()
    }
}

impl clap::ValueEnum for Encryption {
    fn value_variants<'a>() -> &'a [Self] {
        &[Self::Tls, Self::None]
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(clap::builder::PossibleValue::new(match self {
            Self::Tls => "tls",
            Self::None => "none",
        }))
    }
}

/// The server's place for the endpoint, filled once the server state exists
/// (the endpoint refers back to that state).
#[derive(Clone, Default)]
pub(crate) struct NetworkSlot(Arc<OnceLock<NetworkEndpoint>>);

impl NetworkSlot {
    pub(crate) fn set(&self, endpoint: NetworkEndpoint) {
        let _ = self.0.set(endpoint);
    }

    pub(crate) fn get(&self) -> Option<&NetworkEndpoint> {
        self.0.get()
    }
}

/// Network access: its settings and its listener. Cloning shares it.
#[derive(Clone)]
pub(crate) struct NetworkEndpoint(Arc<Inner>);

struct Inner {
    state: Weak<AppState>,
    policy: AccessPolicy,
    keychain: Keychain,
    http_policy: HttpShutdownPolicy,
    /// Held across a change, so changes never interleave.
    work: tokio::sync::Mutex<Work>,
    /// What [`NetworkEndpoint::status`] says, without waiting for a change.
    view: Mutex<View>,
}

struct Work {
    saved: SavedSettings,
    flags: Option<ByFlags>,
    /// The TLS configuration of the certificate with this id, so its key is
    /// read from the keychain once.
    tls: Option<(String, Arc<rustls::ServerConfig>)>,
    running: Option<Running>,
    /// Why it does not listen though it should.
    problem: Option<Problem>,
    /// Pumas is quitting.
    closed: bool,
}

/// What the command line of this run set.
struct ByFlags {
    listen: Listen,
    /// The certificate it supplied, if it did.
    certificate: Option<(certificate::Certificate, Arc<rustls::ServerConfig>)>,
}

/// What it takes to close a listener at once.
#[derive(Clone)]
struct Open {
    admission: Arc<Admission>,
    stop: ShutdownRequest,
}

#[derive(Clone, Default)]
struct View {
    open: Option<Open>,
    enabled: bool,
    listening: bool,
    problem: Option<String>,
    set_by_flags: bool,
    listen: Option<Listen>,
    certificate: Option<certificate::Certificate>,
}

/// Why the listener did not open.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    reason: String,
    /// It may open later by itself, such as when an address is back.
    /// Otherwise somebody has to do something, and trying again could show a
    /// keychain prompt every time.
    passes: bool,
}

impl Problem {
    fn passing(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            passes: true,
        }
    }

    fn lasting(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            passes: false,
        }
    }
}

/// An open listener.
struct Running {
    listen: Listen,
    admission: Arc<Admission>,
    stop: ShutdownRequest,
    serving: JoinHandle<()>,
}

impl Running {
    /// Close it and every connection at once, and wait for its requests to
    /// see that.
    async fn end(self) {
        self.stop.request();
        self.admission.end_all();
        self.drain().await;
    }

    /// Accept no more, and let what is under way finish within the grace.
    async fn drain(mut self) {
        self.stop.request();
        if let Err(error) = (&mut self.serving).await {
            tracing::error!(%error, "the network listener ended badly");
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.admission.end_all();
        self.stop.request();
    }
}

const SET_BY_FLAGS: &str =
    "network access is set by the command line of this Pumas; change it there and start again";
const NOT_CHOSEN: &str = "choose an address and a port first";
const QUITTING: &str = "Pumas is quitting";
const TURNED_OFF: &str = "network access was turned off meanwhile";

fn read_input(input: NetworkEndpointSettingsInput) -> Result<Listen, String> {
    Listen {
        interface: input.interface,
        address: input
            .address
            .parse()
            .map_err(|_| format!("{:?} is not an IP address", input.address))?,
        port: input.port,
        encryption: input.encryption,
        host_names: input.host_names,
    }
    .validated()
}

impl NetworkEndpoint {
    pub(crate) fn new(
        state: &Arc<AppState>,
        http_policy: HttpShutdownPolicy,
    ) -> pumas_library::Result<Self> {
        let saved = SavedSettings::open(&state.api.metadata_dir());
        let endpoint = Self(Arc::new(Inner {
            state: Arc::downgrade(state),
            policy: state.api.access_policy()?,
            keychain: Keychain {
                secrets: state.api.secret_store(),
                quitting: state.shutdown_request.clone(),
                turned_off: Arc::default(),
            },
            http_policy,
            work: tokio::sync::Mutex::new(Work {
                saved,
                flags: None,
                tls: None,
                running: None,
                problem: None,
                closed: false,
            }),
            view: Mutex::default(),
        }));
        Ok(endpoint)
    }

    /// Open what the command line asks for, or else what is saved, and keep
    /// it open. Only flags that cannot be met are an error: they were given
    /// for this run, which must not go on without them.
    pub(crate) async fn start(&self, flags: NetworkFlags) -> Result<(), String> {
        let mut work = self.0.work.lock().await;
        if flags.asked() {
            self.view().set_by_flags = true;
            self.start_with_flags(&mut work, flags).await?;
        }
        self.show(&work);
        drop(work);
        let endpoint = Arc::downgrade(&self.0);
        let quitting = self.0.keychain.quitting.clone();
        tokio::spawn(async move {
            loop {
                let Some(inner) = endpoint.upgrade() else {
                    return;
                };
                Self(inner).look().await;
                tokio::select! {
                    () = tokio::time::sleep(CHECK_EVERY) => {}
                    () = quitting.clone().requested() => return,
                }
            }
        });
        Ok(())
    }

    async fn start_with_flags(&self, work: &mut Work, flags: NetworkFlags) -> Result<(), String> {
        let (Some(address), Some(port)) = (flags.network_address, flags.network_port) else {
            return Err(NOT_CHOSEN.into());
        };
        let networks = read_networks().await;
        let interface = networks
            .addresses()
            .iter()
            .find(|entry| entry.address == address)
            .map(|entry| entry.interface.clone())
            .ok_or_else(|| {
                let known: Vec<_> = networks
                    .addresses()
                    .iter()
                    .map(|entry| entry.address.to_string())
                    .collect();
                format!(
                    "{address} is not an address of this computer; it has: {}",
                    known.join(", ")
                )
            })?;
        let listen = Listen {
            interface,
            address,
            port,
            encryption: flags.network_encryption,
            host_names: flags.network_host_name,
        }
        .validated()?;
        let mut certificate = None;
        if listen.encryption == Encryption::None && flags.network_certificate.is_some() {
            return Err("a certificate has no use with --network-encryption none".into());
        }
        if listen.encryption == Encryption::Tls {
            match (flags.network_certificate, flags.network_certificate_key) {
                (Some(pem), Some(key)) => {
                    let read = |path: PathBuf| async move {
                        tokio::fs::read_to_string(&path)
                            .await
                            .map_err(|error| format!("{} cannot be read: {error}", path.display()))
                    };
                    let supplied = NewCertificate::supplied(
                        &read(pem).await?,
                        &Secret::new(read(key).await?),
                    )?;
                    let config = supplied.server_config()?;
                    certificate = Some((supplied.certificate, config));
                }
                _ => {
                    let current = work.saved.current()?.clone();
                    let (next, new) = self.with_certificate(current.clone(), &listen).await?;
                    // The certificate is saved, unlike the flags: clients
                    // trust it in the next run too.
                    work.saved.save(next)?;
                    self.took(work, &current, new).await;
                }
            }
        }
        work.flags = Some(ByFlags {
            listen: listen.clone(),
            certificate,
        });
        let running = self.open(work, &listen).await.map_err(|it| it.reason)?;
        work.running = Some(running);
        Ok(())
    }

    /// Stop with Pumas: what is under way may finish within the grace.
    pub(crate) async fn shutdown(&self) {
        let mut work = self.0.work.lock().await;
        work.closed = true;
        if let Some(running) = work.running.take() {
            running.drain().await;
        }
        self.show(&work);
    }

    /// Turn network access on or off, or change where it listens. A change
    /// that cannot be made changes nothing.
    pub(crate) async fn set(
        &self,
        enabled: bool,
        listen: Option<NetworkEndpointSettingsInput>,
    ) -> Result<(), String> {
        let listen = listen.map(read_input).transpose()?;
        if !enabled && !self.view().set_by_flags {
            self.end_now();
        }
        let mut work = self.changing().await?;
        if !enabled {
            // What was under way has ended; what comes now is a new choice.
            *self.0.keychain.turned_off() = ShutdownRequest::default();
        }
        let mut next = work.saved.current()?.clone();
        next.listen = listen.or(next.listen);
        next.enabled = enabled;
        if !enabled {
            return self.turn_off(&mut work, next).await;
        }
        let listen = next.listen.clone().ok_or(NOT_CHOSEN)?;
        let new = if listen.encryption == Encryption::Tls {
            let (with, new) = self.with_certificate(next, &listen).await?;
            next = with;
            new
        } else {
            None
        };
        self.apply(&mut work, next, new).await
    }

    /// Replace the certificate with a new one Pumas makes.
    pub(crate) async fn create_certificate(&self) -> Result<(), String> {
        let mut work = self.changing().await?;
        let current = work.saved.current()?.clone();
        let listen = current.listen.clone().ok_or(NOT_CHOSEN)?;
        let made = NewCertificate::make(&listen)?;
        self.use_new(&mut work, current, made).await
    }

    /// Replace the certificate with one the owner supplies.
    pub(crate) async fn use_certificate(&self, pem: &str, key: &Secret) -> Result<(), String> {
        let mut work = self.changing().await?;
        let current = work.saved.current()?.clone();
        let supplied = NewCertificate::supplied(pem, key)?;
        self.use_new(&mut work, current, supplied).await
    }

    async fn use_new(
        &self,
        work: &mut Work,
        mut next: Settings,
        new: NewCertificate,
    ) -> Result<(), String> {
        new.store_key(&self.0.keychain).await?;
        next.certificate = Some(new.certificate.clone());
        self.apply(work, next, Some(new)).await
    }

    async fn changing(&self) -> Result<tokio::sync::MutexGuard<'_, Work>, String> {
        let work = self.0.work.lock().await;
        if work.closed {
            return Err(QUITTING.into());
        }
        if work.flags.is_some() {
            return Err(SET_BY_FLAGS.into());
        }
        Ok(work)
    }

    /// `settings` with a certificate that serves `listen`: the one it has, or
    /// a new one from Pumas whose key is stored.
    async fn with_certificate(
        &self,
        mut settings: Settings,
        listen: &Listen,
    ) -> Result<(Settings, Option<NewCertificate>), String> {
        if let Some(current) = &settings.certificate {
            let checked = CheckedCertificate::read(&current.pem)?;
            let problem = checked.not_valid_now();
            match current.source {
                // Its names are the owner's business: clients may reach it by
                // one that Pumas does not know.
                CertificateSource::Supplied => {
                    return match problem {
                        Some(reason) => {
                            Err(format!("{reason}; supply another, or let Pumas make one"))
                        }
                        None => Ok((settings, None)),
                    }
                }
                CertificateSource::Pumas => {
                    let serves = listen.hosts().iter().all(|host| checked.covers(host));
                    if problem.is_none() && serves {
                        return Ok((settings, None));
                    }
                }
            }
        }
        let made = NewCertificate::make(listen)?;
        made.store_key(&self.0.keychain).await?;
        settings.certificate = Some(made.certificate.clone());
        Ok((settings, Some(made)))
    }

    /// Close the listener and its connections now, also while a change waits
    /// for a keychain, which then ends without opening one.
    fn end_now(&self) {
        self.0.keychain.turned_off().request();
        if let Some(open) = &self.view().open {
            open.stop.request();
            open.admission.end_all();
        }
    }

    /// Close the listener whatever else happens, then save that.
    async fn turn_off(&self, work: &mut Work, next: Settings) -> Result<(), String> {
        if let Some(running) = work.running.take() {
            running.end().await;
        }
        let result = work.saved.save(next).map_err(|reason| {
            format!("network access is closed for now, but would be on again at the next start: {reason}")
        });
        work.problem = result.clone().err().map(Problem::lasting);
        self.show(work);
        result
    }

    /// Make `next` the settings: save them, with the listener as they say. If
    /// that fails, everything is as before, and open answers go on.
    async fn apply(
        &self,
        work: &mut Work,
        next: Settings,
        new: Option<NewCertificate>,
    ) -> Result<(), String> {
        let before = work.saved.current()?.clone();
        let result = self.reopen_and_save(work, next).await;
        match &result {
            Ok(()) => self.took(work, &before, new).await,
            Err(_) => {
                if let Some(new) = new {
                    new.certificate.forget_key(&self.0.keychain).await;
                }
                if before.enabled && work.running.is_none() {
                    self.reopen(work).await;
                }
            }
        }
        self.show(work);
        result
    }

    async fn reopen_and_save(&self, work: &mut Work, next: Settings) -> Result<(), String> {
        let before = work.saved.current()?.clone();
        if next == before && (work.running.is_some() || !next.enabled) {
            return Ok(());
        }
        let Some(listen) = next.listen.clone().filter(|_| next.enabled) else {
            return work.saved.save(next);
        };
        let reason = |problem: Problem| problem.reason;
        let security = self
            .security(work, &listen, next.certificate.as_ref())
            .await
            .map_err(reason)?;
        let place = |listen: &Listen| (listen.address, listen.port);
        let current = work.running.as_ref().map(|running| place(&running.listen));
        if current == Some(place(&listen)) {
            // The port has to be given up first, so all else is checked and
            // saved by then.
            check_address(&read_networks().await, &listen).map_err(reason)?;
            work.saved.save(next)?;
            if let Some(running) = work.running.take() {
                running.end().await;
            }
            match self.bind(&listen, security).await {
                Ok(running) => work.running = Some(running),
                Err(problem) => {
                    work.saved.save(before)?;
                    return Err(problem.reason);
                }
            }
        } else {
            let opened = self.bind(&listen, security).await.map_err(reason)?;
            if let Err(reason) = work.saved.save(next) {
                opened.end().await;
                return Err(reason);
            }
            if let Some(running) = work.running.replace(opened) {
                running.end().await;
            }
        }
        work.problem = None;
        Ok(())
    }

    /// `new` is in use: the key it replaced is not needed any more.
    async fn took(&self, work: &Work, before: &Settings, new: Option<NewCertificate>) {
        let current = work
            .saved
            .current()
            .ok()
            .and_then(|now| now.certificate.as_ref());
        if let (Some(_), Some(old)) = (new, &before.certificate) {
            if current.is_some_and(|current| current.id != old.id) {
                old.forget_key(&self.0.keychain).await;
            }
        }
    }

    /// Close a listener whose address is gone or not safe any more, and open
    /// one that can be opened again.
    async fn look(&self) {
        let mut work = self.0.work.lock().await;
        if work.closed {
            return;
        }
        if let Some(running) = &work.running {
            let problem = if running.serving.is_finished() {
                Some(Problem::passing("the network listener stopped"))
            } else {
                check_address(&read_networks().await, &running.listen).err()
            };
            let Some(problem) = problem else {
                return;
            };
            tracing::warn!("Network access stopped: {}", problem.reason);
            work.problem = Some(problem);
            if let Some(running) = work.running.take() {
                running.end().await;
            }
        } else if work.problem.as_ref().is_none_or(|problem| problem.passes) {
            self.reopen(&mut work).await;
        }
        self.show(&work);
    }

    /// Open the listener that should be open, or note why it is not.
    async fn reopen(&self, work: &mut Work) {
        let wanted = match (&work.flags, work.saved.current()) {
            (Some(flags), _) => Some(flags.listen.clone()),
            (None, Ok(settings)) => settings.listen.clone().filter(|_| settings.enabled),
            (None, Err(_)) => None,
        };
        let Some(listen) = wanted else {
            work.problem = None;
            return;
        };
        match self.open(work, &listen).await {
            Ok(running) => {
                work.running = Some(running);
                work.problem = None;
            }
            Err(problem) => {
                if work.problem.as_ref() != Some(&problem) {
                    tracing::warn!("Network access is on but not available: {}", problem.reason);
                }
                work.problem = Some(problem);
            }
        }
    }

    async fn open(&self, work: &mut Work, listen: &Listen) -> Result<Running, Problem> {
        let certificate = work
            .saved
            .current()
            .ok()
            .and_then(|settings| settings.certificate.clone());
        let security = self.security(work, listen, certificate.as_ref()).await?;
        self.bind(listen, security).await
    }

    async fn security(
        &self,
        work: &mut Work,
        listen: &Listen,
        certificate: Option<&certificate::Certificate>,
    ) -> Result<Security, Problem> {
        if listen.encryption == Encryption::None {
            return Ok(Security::Plain);
        }
        let by_flags = work
            .flags
            .as_ref()
            .and_then(|flags| flags.certificate.as_ref());
        if let Some((_, config)) = by_flags {
            return Ok(Security::Tls(config.clone()));
        }
        let certificate = certificate.ok_or_else(|| {
            Problem::lasting("there is no certificate; turn network access on again")
        })?;
        if let Some((_, config)) = work.tls.as_ref().filter(|(id, _)| *id == certificate.id) {
            return Ok(Security::Tls(config.clone()));
        }
        let config = certificate
            .server_config(&self.0.keychain)
            .await
            .map_err(Problem::lasting)?;
        work.tls = Some((certificate.id.clone(), config.clone()));
        Ok(Security::Tls(config))
    }

    async fn bind(&self, listen: &Listen, security: Security) -> Result<Running, Problem> {
        let state = self
            .0
            .state
            .upgrade()
            .filter(|state| !state.shutdown_request.is_requested())
            .ok_or_else(|| Problem::lasting(QUITTING))?;
        check_address(&read_networks().await, listen)?;
        let turned_off = self.0.keychain.turned_off().clone();
        let address = SocketAddr::new(listen.address, listen.port);
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .map_err(|error| {
                Problem::passing(match error.kind() {
                    std::io::ErrorKind::AddrInUse => format!(
                        "port {} is already in use at {}; stop the program that uses it, or choose another port",
                        listen.port, listen.address
                    ),
                    std::io::ErrorKind::PermissionDenied => format!(
                        "the system does not let Pumas use port {}; choose one above 1023",
                        listen.port
                    ),
                    _ => format!("Pumas cannot listen at {address}: {error}"),
                })
            })?;
        if turned_off.is_requested() {
            return Err(Problem::lasting(TURNED_OFF));
        }
        let admission = Arc::new(Admission::default());
        let router = routes::router(Arc::new(routes::Shared {
            state,
            policy: self.0.policy.clone(),
            admission: admission.clone(),
            hosts: listen.hosts(),
        }));
        let stop = ShutdownRequest::default();
        let serve = crate::http_transport::serve_owned_listener(
            Incoming::new(listener, security, listen, admission.clone()),
            router,
            stop.clone(),
            self.0.http_policy,
            ConnectionPolicy {
                max_connections: admission::STRANGERS_OPEN + admission::KEY_HOLDERS,
                header_read_timeout: HEAD_WAIT,
                max_head_bytes: Some(MAX_HEAD_BYTES),
            },
        );
        let revoked = end_outdated(self.0.policy.clone(), admission.clone());
        let serving = tokio::spawn(async move {
            tokio::select! {
                result = serve => if let Err(error) = result {
                    tracing::error!("The network listener failed: {error:#}");
                },
                never = revoked => match never {},
            }
        });
        // From here on `end_now` finds it; what came just before is seen.
        self.view().open = Some(Open {
            admission: admission.clone(),
            stop: stop.clone(),
        });
        if turned_off.is_requested() {
            stop.request();
            admission.end_all();
        }
        tracing::info!(%address, encryption = ?listen.encryption, "Network access to the models is on");
        Ok(Running {
            listen: listen.clone(),
            admission,
            stop,
            serving,
        })
    }

    fn view(&self) -> std::sync::MutexGuard<'_, View> {
        self.0.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Update what [`Self::status`] says.
    fn show(&self, work: &Work) {
        let saved = work.saved.current();
        let flags = work.flags.as_ref();
        let open = work.running.as_ref().map(|running| Open {
            admission: running.admission.clone(),
            stop: running.stop.clone(),
        });
        *self.view() = View {
            open,
            enabled: flags.is_some() || saved.as_ref().is_ok_and(|settings| settings.enabled),
            listening: work.running.is_some(),
            problem: work
                .problem
                .as_ref()
                .map(|problem| problem.reason.clone())
                .or_else(|| saved.clone().err().filter(|_| flags.is_none())),
            set_by_flags: flags.is_some(),
            listen: flags.map(|flags| flags.listen.clone()).or_else(|| {
                saved
                    .as_ref()
                    .ok()
                    .and_then(|settings| settings.listen.clone())
            }),
            certificate: flags
                .and_then(|flags| Some(flags.certificate.as_ref()?.0.clone()))
                .or_else(|| {
                    saved
                        .as_ref()
                        .ok()
                        .and_then(|settings| settings.certificate.clone())
                }),
        };
    }

    pub(crate) async fn status(&self) -> NetworkEndpointStatus {
        let view = self.view().clone();
        let networks = read_networks().await;
        let addresses = networks.addresses();
        let chosen = view.listen.as_ref();
        let reach = chosen.and_then(|listen| {
            addresses
                .iter()
                .find(|entry| {
                    entry.address == listen.address && entry.interface == listen.interface
                })
                .map(|entry| networks.reach(entry))
        });
        let certificate = (view.certificate.as_ref())
            .and_then(|certificate| CheckedCertificate::read(&certificate.pem).ok());
        let client_host = |listen: &Listen| listen.client_host(certificate.as_ref());
        NetworkEndpointStatus {
            enabled: view.enabled,
            listening: view.listening,
            problem: view.problem,
            set_by_flags: view.set_by_flags,
            settings: chosen.map(|listen| NetworkEndpointSettings {
                interface: listen.interface.clone(),
                address: listen.address.to_string(),
                port: listen.port,
                encryption: listen.encryption,
                host_names: listen.host_names.clone(),
            }),
            base_url: chosen.map(|listen| listen.base_url(&client_host(listen))),
            addresses: addresses
                .iter()
                .map(|entry| {
                    let reach = networks.reach(entry);
                    NetworkAddress {
                        interface: entry.interface.clone(),
                        address: entry.address.to_string(),
                        reach,
                        who_can_connect: reach.description().into(),
                        plain_http_refusal: networks
                            .plain_http_refusal(&entry.interface, entry.address),
                    }
                })
                .collect(),
            certificate: view
                .certificate
                .as_ref()
                .and_then(|certificate| describe(certificate, chosen)),
            encryption_unavailable: self.0.keychain.unavailable(),
            firewall: chosen
                .zip(reach)
                .and_then(|(listen, reach)| advice::firewall(listen, reach)),
            examples: chosen
                .map(|listen| advice::examples(listen, &client_host(listen)))
                .unwrap_or_default(),
        }
    }
}

/// Whether `listen` can be opened on this computer's networks as they are.
fn check_address(networks: &LocalNetworks, listen: &Listen) -> Result<(), Problem> {
    if !networks.has(&listen.interface, listen.address) {
        return Err(Problem::passing(format!(
            "{} is not an address of {} on this computer now; Pumas listens once it is",
            listen.address, listen.interface
        )));
    }
    match listen.encryption {
        Encryption::Tls => Ok(()),
        Encryption::None => networks
            .plain_http_refusal(&listen.interface, listen.address)
            .map_or(Ok(()), |reason| {
                Err(Problem::passing(format!(
                    "plain HTTP is refused, because {reason}"
                )))
            }),
    }
}

/// Close the connections of each key that is revoked or given a new value.
async fn end_outdated(policy: AccessPolicy, admission: Arc<Admission>) -> std::convert::Infallible {
    let mut changes = policy.subscribe();
    loop {
        if changes.changed().await.is_err() {
            return std::future::pending().await;
        }
        let snapshot = policy.snapshot();
        admission.end_outdated(|shown| {
            routes::key_version(&snapshot, &shown.id).as_ref() == Some(&shown.version)
        });
    }
}

fn describe(
    certificate: &certificate::Certificate,
    listen: Option<&Listen>,
) -> Option<NetworkCertificate> {
    let checked = CheckedCertificate::read(&certificate.pem).ok()?;
    let unnamed = || {
        let listen = listen?;
        let covers = |host: &String| checked.covers(host);
        let own = std::iter::once(listen.address.to_string()).chain(listen.host_names.clone());
        (!own.into_iter().any(|host| covers(&host))).then(|| {
            format!(
                "it is not for {}, so clients refuse it there; add a host name that it is for",
                listen.address
            )
        })
    };
    Some(NetworkCertificate {
        source: certificate.source,
        problem: checked.not_valid_now().or_else(unnamed),
        fingerprint_sha256: checked.fingerprint.clone(),
        pem: certificate.pem.clone(),
        expires_at: checked.not_after.to_rfc3339(),
        hosts: checked.hosts,
    })
}

#[cfg(test)]
pub(crate) mod tests;
