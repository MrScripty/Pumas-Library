//! The policy's state: loading, changing, saving and answering from it.

use super::keys::{self, KeyDigest};
use super::{
    AccessError, AccessQuery, Decision, Denial, DenialCode, EndpointKeyRecord, Grant, GrantRequest,
    IssuedEndpointKey, KeyRefusal, KeyRefusalCode, ModelRef, ModelSelector, Principal,
    RevokedEndpointKey, OWNER_LOCAL_GRANT,
};
use crate::platform::store_lifetime::StoreLifetime;
use crate::secret_store::{SecretKind, SecretStore};
use futures::future::{BoxFuture, FutureExt, Shared};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::watch;

/// The policy file's name, in the launcher data's `metadata` directory.
pub const POLICY_FILE: &str = "access_policy.json";

const POLICY_VERSION: u32 = 1;

/// How long checking or revoking a key waits for the keychain, which may be
/// showing an unlock prompt. The keychain work goes on after that.
const KEYCHAIN_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    version: u32,
    #[serde(default)]
    grants: Vec<Grant>,
    #[serde(default)]
    keys: Vec<EndpointKeyRecord>,
    #[serde(default)]
    require_endpoint_key: bool,
    /// Settings of earlier versions already turned into grants, by the name
    /// of where they came from. Each is taken over once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    imported: BTreeSet<String>,
}

impl Default for PolicyDocument {
    fn default() -> Self {
        Self {
            version: POLICY_VERSION,
            grants: Vec::new(),
            keys: Vec::new(),
            require_endpoint_key: false,
            imported: BTreeSet::new(),
        }
    }
}

/// The policy as the owner sees it. Holds no key values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessSnapshot {
    /// The built-in grant first, then the owner's, in the order they were
    /// first set.
    pub grants: Vec<Grant>,
    /// Every key made, revoked ones included.
    pub keys: Vec<EndpointKeyRecord>,
    /// Whether requests without an endpoint key are refused on `/v1` and
    /// model operations. Off by default; on when the saved policy cannot be
    /// read and does not say.
    pub require_endpoint_key: bool,
    /// Why the saved policy cannot be used, when it cannot. Only the
    /// built-in grant then applies, and no change is accepted.
    pub unavailable: Option<String>,
}

/// A saved policy that cannot be used.
#[derive(Debug, Clone)]
struct Unreadable {
    reason: String,
    /// What the file still says about requiring an endpoint key.
    require_endpoint_key: Option<bool>,
}

type KeyRead = Shared<BoxFuture<'static, Result<Option<KeyDigest>, AccessError>>>;

struct Inner {
    path: PathBuf,
    secrets: SecretStore,
    /// Keeps the launcher data ours while this policy may still write to it:
    /// a handle kept, or a keychain prompt open, after its `PumasApi` is gone
    /// must not write over the next owner's changes. Holds nothing on Windows
    /// (see [`StoreLifetime`]).
    _store_lifetime: StoreLifetime,
    /// The saved policy, or why it cannot be read.
    state: RwLock<Result<Arc<PolicyDocument>, Unreadable>>,
    /// Held across a change and its save, so changes never interleave.
    /// Decisions read `state` and never wait for the disk.
    changing: Mutex<()>,
    /// `state` has a change that could not be saved; the next one saves it.
    unsaved: AtomicBool,
    /// Held across work on the keychain's endpoint keys.
    changing_keys: Mutex<()>,
    /// Keys being read from the secret store: one read for each, however
    /// many requests wait for it.
    reading: Mutex<HashMap<String, KeyRead>>,
    /// Digests of keys already read from the secret store.
    verifiers: Mutex<HashMap<String, KeyDigest>>,
    /// Plugins that may be principals: `None` when current, else why not.
    plugins: RwLock<BTreeMap<String, Option<String>>>,
    revision: watch::Sender<u64>,
}

/// The one access policy. Cloning shares it.
#[derive(Clone)]
pub struct AccessPolicy {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for AccessPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessPolicy")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn read(path: &Path) -> Result<PolicyDocument, Unreadable> {
    read_document(path).map_err(|reason| Unreadable {
        reason: format!("{reason}. Move the file away to start again with the default policy"),
        require_endpoint_key: crate::metadata::atomic_read_json::<serde_json::Value>(path)
            .ok()
            .flatten()
            .and_then(|saved| saved.get("require_endpoint_key")?.as_bool()),
    })
}

fn read_document(path: &Path) -> Result<PolicyDocument, String> {
    let document = crate::metadata::atomic_read_json::<PolicyDocument>(path)
        .map_err(|error| {
            format!(
                "the access policy at {} cannot be read: {error}",
                path.display()
            )
        })?
        .unwrap_or_default();
    if document.version != POLICY_VERSION {
        return Err(format!(
            "the access policy at {} is version {}; this Pumas reads version {POLICY_VERSION}",
            path.display(),
            document.version
        ));
    }
    Ok(document)
}

impl AccessPolicy {
    /// Open the policy saved in `metadata_dir`. No file is the default
    /// policy. A file that cannot be read is kept as it is: the policy then
    /// allows only what is built in, refuses changes, and says why.
    pub fn open(metadata_dir: &Path, secrets: SecretStore) -> Self {
        Self::open_owned(metadata_dir, secrets, StoreLifetime::default())
    }

    /// [`Self::open`] in launcher data that `store_lifetime` holds.
    pub(crate) fn open_owned(
        metadata_dir: &Path,
        secrets: SecretStore,
        store_lifetime: StoreLifetime,
    ) -> Self {
        let path = metadata_dir.join(POLICY_FILE);
        let state = read(&path).map(Arc::new);
        if let Err(unreadable) = &state {
            tracing::warn!("{}", unreadable.reason);
        }
        Self {
            inner: Arc::new(Inner {
                path,
                secrets,
                _store_lifetime: store_lifetime,
                state: RwLock::new(state),
                changing: Mutex::new(()),
                unsaved: AtomicBool::new(false),
                changing_keys: Mutex::new(()),
                reading: Mutex::default(),
                verifiers: Mutex::default(),
                plugins: RwLock::default(),
                revision: watch::Sender::new(0),
            }),
        }
    }

    fn state(&self) -> Result<Arc<PolicyDocument>, Unreadable> {
        self.inner
            .state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The saved policy, for a change to it.
    fn readable(&self) -> Result<Arc<PolicyDocument>, AccessError> {
        self.state()
            .map_err(|unreadable| AccessError::unavailable(unreadable.reason))
    }

    /// Apply `change` to a copy, save it, then use it. A change that fails
    /// to save changes nothing.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut PolicyDocument) -> Result<T, AccessError>,
    ) -> Result<T, AccessError> {
        self.change_and(false, change)
    }

    /// [`Self::change`]; with `regardless`, a change that fails to save
    /// applies all the same and is saved with the next one.
    fn change_and<T>(
        &self,
        regardless: bool,
        change: impl FnOnce(&mut PolicyDocument) -> Result<T, AccessError>,
    ) -> Result<T, AccessError> {
        let _changing = lock(&self.inner.changing);
        let current = self.readable()?;
        let mut document = PolicyDocument::clone(&current);
        let result = change(&mut document)?;
        let changed = document != *current;
        if !changed && !self.inner.unsaved.load(Ordering::SeqCst) {
            return Ok(result);
        }
        let saved = self.save(&document);
        if saved.is_ok() || regardless {
            self.inner.unsaved.store(saved.is_err(), Ordering::SeqCst);
            *self
                .inner
                .state
                .write()
                .unwrap_or_else(PoisonError::into_inner) = Ok(Arc::new(document));
            if changed {
                self.changed();
            }
        }
        saved.map(|()| result)
    }

    fn save(&self, document: &PolicyDocument) -> Result<(), AccessError> {
        if let Err(error) = crate::metadata::atomic_write_json(&self.inner.path, document, false) {
            // The file may have been replaced and only its directory not
            // synced. The change then is the saved policy, and applies.
            if !read_document(&self.inner.path).is_ok_and(|saved| saved == *document) {
                return Err(AccessError::unavailable(format!(
                    "the access policy cannot be saved: {error}"
                )));
            }
            tracing::warn!("{error}");
        }
        Ok(())
    }

    fn changed(&self) {
        self.inner.revision.send_modify(|revision| *revision += 1);
    }

    /// Changes each time a decision may.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.inner.revision.subscribe()
    }

    pub fn snapshot(&self) -> AccessSnapshot {
        let (document, require_endpoint_key, unavailable) = match self.state() {
            Ok(document) => {
                let required = document.require_endpoint_key;
                (document, required, None)
            }
            // Unless the file says otherwise, the owner may have required one.
            Err(unreadable) => (
                Arc::default(),
                unreadable.require_endpoint_key.unwrap_or(true),
                Some(unreadable.reason),
            ),
        };
        AccessSnapshot {
            grants: std::iter::once(owner_local_grant())
                .chain(document.grants.iter().cloned())
                .collect(),
            keys: document.keys.clone(),
            require_endpoint_key,
            unavailable,
        }
    }

    /// The grants of `principal`, the built-in one included.
    pub fn grants_of(&self, principal: &Principal) -> Vec<Grant> {
        self.snapshot()
            .grants
            .into_iter()
            .filter(|grant| grant.principal == *principal)
            .collect()
    }

    /// The principal of a `/v1` or model-operations request that presents no
    /// endpoint key: the owner, unless keys are required.
    pub fn authenticate_without_key(&self) -> Result<Principal, KeyRefusal> {
        let snapshot = self.snapshot();
        if !snapshot.require_endpoint_key {
            return Ok(Principal::Owner);
        }
        let (code, reason) = if snapshot.unavailable.is_none() {
            (
                KeyRefusalCode::Missing,
                "this Pumas requires an endpoint key; send one as Authorization: Bearer <key>",
            )
        } else {
            (
                KeyRefusalCode::Unverifiable,
                "Pumas cannot read its saved access policy, which may require an endpoint key",
            )
        };
        Err(KeyRefusal {
            code,
            reason: reason.to_owned(),
        })
    }

    /// Require an endpoint key on `/v1` and model operations, or stop
    /// requiring one. Pumas's own window is not affected.
    pub fn set_require_endpoint_key(&self, required: bool) -> Result<(), AccessError> {
        self.change(|document| {
            document.require_endpoint_key = required;
            Ok(())
        })
    }

    /// Say that the plugin `id` can be a principal, or why it cannot be one
    /// now (`not_current`), such as a removed enrolment.
    pub fn set_plugin(&self, id: &str, not_current: Option<String>) -> Result<(), AccessError> {
        Principal::plugin(id)?;
        let earlier = self
            .inner
            .plugins
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_owned(), not_current.clone());
        if earlier != Some(not_current) {
            self.changed();
        }
        Ok(())
    }

    /// Why `principal` cannot be allowed anything now, if it cannot.
    fn refused_principal(&self, principal: &Principal) -> Option<Denial> {
        let deny = |code, reason: String| Some(Denial { code, reason });
        match principal {
            Principal::Owner => None,
            Principal::Plugin(id) => {
                let plugins = self
                    .inner
                    .plugins
                    .read()
                    .unwrap_or_else(PoisonError::into_inner);
                match plugins.get(id) {
                    Some(None) => None,
                    Some(Some(reason)) => deny(DenialCode::PrincipalNotCurrent, reason.clone()),
                    None => deny(
                        DenialCode::UnknownPrincipal,
                        format!("Pumas has no plugin {id:?} that uses models"),
                    ),
                }
            }
            Principal::EndpointKey(id) => match self.state() {
                Err(_) => deny(DenialCode::PolicyUnavailable, UNREADABLE.into()),
                Ok(document) => match document.keys.iter().find(|key| key.id == *id) {
                    None => deny(
                        DenialCode::UnknownPrincipal,
                        "Pumas has no such endpoint key".into(),
                    ),
                    Some(key) if key.revoked_at.is_some() => deny(
                        DenialCode::PrincipalNotCurrent,
                        "this endpoint key was revoked".into(),
                    ),
                    Some(_) => None,
                },
            },
        }
    }

    /// Whether a principal may use a model for an operation. The first step
    /// that fails gives the reason: the principal, the model, the grants.
    pub fn decide(&self, query: &AccessQuery<'_>) -> Decision {
        let deny = |code, reason: &str| {
            Decision::Deny(Denial {
                code,
                reason: reason.to_owned(),
            })
        };
        if let Some(denial) = self.refused_principal(query.principal) {
            return Decision::Deny(denial);
        }
        if !query.model_exists {
            return deny(
                DenialCode::UnknownModel,
                "no model with this id is served, in the library or in a provider's catalog",
            );
        }
        let snapshot = self.snapshot();
        let covering: Vec<&Grant> = snapshot
            .grants
            .iter()
            .filter(|grant| grant.principal == *query.principal && grant.covers_model(query.model))
            .collect();
        if let Some(grant) = covering
            .iter()
            .find(|grant| grant.covers_operation(query.operation))
        {
            return Decision::Allow {
                grant: grant.id.clone(),
            };
        }
        if snapshot.unavailable.is_some() {
            return deny(DenialCode::PolicyUnavailable, UNREADABLE);
        }
        let who = match query.principal {
            Principal::Owner => {
                "a request without an endpoint key runs as the owner, and the owner"
            }
            Principal::Plugin(_) => "this plugin",
            Principal::EndpointKey(_) => "this endpoint key",
        };
        if covering.is_empty() {
            return deny(
                DenialCode::ModelNotGranted,
                &format!("{who} has not been granted this model"),
            );
        }
        let operation = query
            .operation
            .first()
            .map_or("any operation", |name| name.as_str());
        deny(
            DenialCode::OperationNotGranted,
            &format!("{who} has been granted this model, but not for {operation}"),
        )
    }

    /// Set a grant. One of the same principal and selector is replaced and
    /// keeps its id.
    pub fn set_grant(&self, request: GrantRequest) -> Result<Grant, AccessError> {
        request.validate()?;
        self.change(|document| {
            self.check_principal(&request.principal)?;
            upsert(document, request)
        })
    }

    /// Replace every single-model grant of `principal` with the ones that
    /// `next` makes of them, in its order, in one change: no other change
    /// comes between. Its other grants stay. An error of `next` is the
    /// reason nothing changed.
    pub fn replace_model_grants(
        &self,
        principal: &Principal,
        next: impl FnOnce(&[Grant]) -> Result<Vec<GrantRequest>, String>,
    ) -> Result<Vec<Grant>, AccessError> {
        self.change(|document| {
            self.check_principal(principal)?;
            let is_replaced = |grant: &Grant| {
                grant.principal == *principal
                    && matches!(grant.selector, ModelSelector::Model { .. })
            };
            let (old, kept) = document.grants.drain(..).partition(is_replaced);
            document.grants = kept;
            let old: Vec<Grant> = old;
            let requests = next(&old).map_err(AccessError::invalid)?;
            for (index, request) in requests.iter().enumerate() {
                request.validate()?;
                if request.principal != *principal
                    || !matches!(request.selector, ModelSelector::Model { .. })
                {
                    return Err(AccessError::invalid(
                        "only single-model grants of one principal can be replaced together",
                    ));
                }
                if requests[..index]
                    .iter()
                    .any(|earlier| earlier.selector == request.selector)
                {
                    return Err(AccessError::invalid("a model is granted twice"));
                }
            }
            let first = document.grants.len();
            for request in requests {
                let earlier = old.iter().find(|grant| grant.selector == request.selector);
                let mut grant = upsert(document, request)?;
                if let Some(earlier) = earlier {
                    grant.id = earlier.id.clone();
                    grant.created_at = earlier.created_at.clone();
                    document.grants.pop();
                    document.grants.push(grant);
                }
            }
            Ok(document.grants[first..].to_vec())
        })
    }

    /// Take over the models an earlier version kept for `principal` in the
    /// settings `source`, in one change. Done once per source: later calls
    /// change nothing and answer `false`, whatever the grants are by then.
    pub fn import_model_grants(
        &self,
        source: &str,
        principal: &Principal,
        requests: Vec<GrantRequest>,
    ) -> Result<bool, AccessError> {
        for request in &requests {
            request.validate()?;
            if request.principal != *principal {
                return Err(AccessError::invalid(
                    "only one principal's grants can be taken over together",
                ));
            }
        }
        self.change(|document| {
            self.check_principal(principal)?;
            if !document.imported.insert(source.to_owned()) {
                return Ok(false);
            }
            for request in requests {
                upsert(document, request)?;
            }
            Ok(true)
        })
    }

    /// Remove the grant `id` and return it.
    pub fn remove_grant(&self, id: &str) -> Result<Grant, AccessError> {
        if id == OWNER_LOCAL_GRANT {
            return Err(AccessError::invalid(
                "the owner's use of local models is built in and cannot be removed; require an endpoint key to refuse requests that do not have one",
            ));
        }
        self.change(|document| {
            let index = document
                .grants
                .iter()
                .position(|grant| grant.id == id)
                .ok_or_else(|| AccessError::not_found("there is no access grant with this id"))?;
            Ok(document.grants.remove(index))
        })
    }

    /// Follow a library model that moved: grants of `old` become grants of
    /// `new`. A model never moves onto another, so a grant that already names
    /// `new` was made for a model that is gone, and must not open this one.
    /// The model has moved already, so this applies even if it cannot be
    /// saved now.
    pub(crate) fn relocate_model(&self, old: &str, new: &str) -> Result<(), AccessError> {
        let one = |id| {
            Ok(ModelSelector::Model {
                model: ModelRef::local(id)?,
            })
        };
        let (old, new) = (one(old)?, one(new)?);
        if old == new {
            return Ok(());
        }
        self.change_and(true, |document| {
            document.grants.retain(|grant| grant.selector != new);
            for grant in &mut document.grants {
                if grant.selector == old {
                    grant.selector = new.clone();
                }
            }
            Ok(())
        })
    }

    /// Refuse a grant to a principal that does not exist. Called within a
    /// change, so a key revoked meanwhile gets none.
    fn check_principal(&self, principal: &Principal) -> Result<(), AccessError> {
        match self.refused_principal(principal) {
            // A connector's models can be chosen before it is enrolled.
            Some(denial)
                if denial.code == DenialCode::PrincipalNotCurrent
                    && matches!(principal, Principal::Plugin(_)) =>
            {
                Ok(())
            }
            Some(denial) if denial.code == DenialCode::UnknownPrincipal => {
                Err(AccessError::not_found(denial.reason))
            }
            Some(denial) if denial.code == DenialCode::PolicyUnavailable => Err(self
                .readable()
                .err()
                .unwrap_or_else(|| AccessError::unavailable(denial.reason))),
            Some(denial) => Err(AccessError::invalid(denial.reason)),
            None => Ok(()),
        }
    }

    // ---------------------------------------------------------------- keys

    /// Make an endpoint key. Its value is in the answer, and only there and
    /// in the secret store. A new key has no grants.
    pub async fn create_endpoint_key(
        &self,
        label: &str,
        user: Option<&str>,
    ) -> Result<IssuedEndpointKey, AccessError> {
        let label = label_of("label", label)?;
        let user = user.map(|user| label_of("user", user)).transpose()?;
        self.on_keychain(move |policy, secrets| {
            policy.readable()?;
            let record = EndpointKeyRecord {
                id: keys::random_id(),
                label,
                user,
                created_at: now(),
                rotated_at: None,
                revoked_at: None,
            };
            let key = keys::generate(&record.id);
            secrets
                .store(SecretKind::EndpointKey, &record.id, &key)
                .map_err(|refusal| AccessError::unavailable(refusal.into_reason()))?;
            let saved = policy.change(|document| {
                document.keys.push(record.clone());
                Ok(())
            });
            if let Err(error) = saved {
                // No record names it, so it must not stay behind.
                if let Err(refusal) = secrets.delete(SecretKind::EndpointKey, &record.id) {
                    tracing::warn!("An unused endpoint key stays in the keychain: {refusal}");
                }
                return Err(error);
            }
            policy.remember(&record.id, key.expose());
            Ok(IssuedEndpointKey { record, key })
        })
        .await
    }

    /// Give the key `id` a new value. The old one is refused from now on.
    pub async fn rotate_endpoint_key(&self, id: &str) -> Result<IssuedEndpointKey, AccessError> {
        let id = id.to_owned();
        self.on_keychain(move |policy, secrets| {
            let mut record = current_key(&mut PolicyDocument::clone(&*policy.readable()?), &id)?.clone();
            let old = secrets
                .load(SecretKind::EndpointKey, &id)
                .map_err(|refusal| AccessError::unavailable(refusal.into_reason()))?;
            let key = keys::generate(&id);
            secrets
                .store(SecretKind::EndpointKey, &id, &key)
                .map_err(|refusal| AccessError::unavailable(refusal.into_reason()))?;
            record.rotated_at = Some(now());
            // Before the record changes: whoever sees `rotated_at` must not
            // still be able to use the old value.
            policy.forget(&id);
            let saved = policy.change(|document| {
                // It may have been revoked while the keychain worked.
                current_key(document, &id)?.rotated_at = record.rotated_at.clone();
                Ok(())
            });
            if let Err(error) = saved {
                // The answer will not carry the new value: keep the old one.
                let restored = match &old {
                    Some(old) => secrets.store(SecretKind::EndpointKey, &id, old),
                    None => secrets.delete(SecretKind::EndpointKey, &id),
                };
                if let Err(refusal) = restored {
                    return Err(AccessError::unavailable(format!(
                        "{error}, and the key's earlier value could not be put back ({refusal}); rotate the key again"
                    )));
                }
                return Err(error);
            }
            policy.remember(&id, key.expose());
            Ok(IssuedEndpointKey { record, key })
        })
        .await
    }

    /// Revoke the key `id`: refused from now on, and its grants removed. Its
    /// record stays, so reports can name it.
    pub async fn revoke_endpoint_key(&self, id: &str) -> Result<RevokedEndpointKey, AccessError> {
        let (policy, key) = (self.clone(), id.to_owned());
        // Refused first, without waiting for the keychain: one that does not
        // answer or cannot delete must not leave the key working.
        let record = crate::secret_store::off_runtime(move || {
            let principal = Principal::EndpointKey(key.clone());
            let record = policy.change(|document| {
                let record = key_record(document, &key)?;
                record.revoked_at.get_or_insert_with(now);
                let record = record.clone();
                document.grants.retain(|grant| grant.principal != principal);
                Ok(record)
            })?;
            policy.forget(&key);
            Ok(record)
        })
        .await
        .map_err(|error| AccessError::unavailable(error.to_string()))??;
        let key = id.to_owned();
        let removal = self.on_keychain(move |_, secrets| {
            secrets
                .delete(SecretKind::EndpointKey, &key)
                .map(drop)
                .map_err(|refusal| AccessError::unavailable(refusal.into_reason()))
        });
        let not_removed = match tokio::time::timeout(KEYCHAIN_WAIT, removal).await {
            Ok(removed) => removed.err().map(|error| error.reason().to_owned()),
            Err(_) => Some(NO_ANSWER.to_owned()),
        };
        Ok(RevokedEndpointKey {
            record,
            not_removed,
        })
    }

    /// Whether text holds an endpoint key, or most of one, so it must not be
    /// shown.
    pub fn is_endpoint_key(text: &str) -> bool {
        keys::resembles_key(text)
    }

    /// Whether an `Authorization` value is meant as an endpoint key, valid
    /// or not: something in it starts as every key does. Anything else (such
    /// as the placeholder many OpenAI clients insist on sending) is not one.
    pub fn claims_endpoint_key(authorization: &str) -> bool {
        keys::holds_key_start(authorization)
    }

    /// The principal a presented endpoint key establishes, or why it is
    /// refused. A refused key is never the owner.
    pub async fn authenticate(&self, presented: &str) -> Result<Principal, KeyRefusal> {
        let refusal = |code, reason: &str| KeyRefusal {
            code,
            reason: reason.to_owned(),
        };
        const UNKNOWN: &str = "this is not an endpoint key of this Pumas, or the key was rotated";
        let unknown = || refusal(KeyRefusalCode::Unknown, UNKNOWN);
        let id = keys::id_of(presented).ok_or_else(unknown)?;
        let principal = Principal::EndpointKey(id.to_owned());
        let current = || match self.refused_principal(&principal) {
            None => Ok(()),
            Some(denial) => Err(match denial.code {
                DenialCode::PrincipalNotCurrent => refusal(KeyRefusalCode::Revoked, &denial.reason),
                DenialCode::PolicyUnavailable => {
                    refusal(KeyRefusalCode::Unverifiable, &denial.reason)
                }
                _ => unknown(),
            }),
        };
        current()?;
        let verifier = match self.known(id) {
            Some(verifier) => verifier,
            None => {
                let read = self.read_verifier(id).await;
                // It may have been revoked while the keychain was read; that
                // is then the reason.
                current()?;
                read?
            }
        };
        if !keys::matches(&keys::digest(presented), &verifier) {
            return Err(unknown());
        }
        current()?;
        Ok(principal)
    }

    /// Read the key `id` from the secret store to check it from now on.
    async fn read_verifier(&self, id: &str) -> Result<KeyDigest, KeyRefusal> {
        let read = lock(&self.inner.reading)
            .entry(id.to_owned())
            .or_insert_with(|| {
                let (policy, wanted) = (self.clone(), id.to_owned());
                async move {
                    policy
                        .on_keychain(move |policy, secrets| {
                            let read = match policy.known(&wanted) {
                                Some(known) => Ok(Some(known)),
                                None => secrets
                                    .load(SecretKind::EndpointKey, &wanted)
                                    .map(|key| {
                                        key.map(|key| policy.remember(&wanted, key.expose()))
                                    })
                                    .map_err(|refusal| {
                                        AccessError::unavailable(refusal.into_reason())
                                    }),
                            };
                            // Nobody may be waiting any more, and a later
                            // check must not be given this answer.
                            lock(&policy.inner.reading).remove(&wanted);
                            read
                        })
                        .await
                }
                .boxed()
                .shared()
            })
            .clone();
        let answer = tokio::time::timeout(KEYCHAIN_WAIT, read.clone()).await;
        if answer.is_ok() {
            // Also when the read could not start.
            let mut reading = lock(&self.inner.reading);
            if reading.get(id).is_some_and(|now| now.ptr_eq(&read)) {
                reading.remove(id);
            }
        }
        let (code, reason) = match answer {
            Ok(Ok(Some(verifier))) => return Ok(verifier),
            Ok(Ok(None)) => (
                KeyRefusalCode::Unknown,
                "this endpoint key is no longer in the OS keychain, so it cannot be used; rotate it in Pumas to get a new value".to_owned(),
            ),
            Ok(Err(error)) => (KeyRefusalCode::Unverifiable, error.reason().to_owned()),
            Err(_) => (
                KeyRefusalCode::Unverifiable,
                format!("{NO_ANSWER}; try again once it is unlocked"),
            ),
        };
        Err(KeyRefusal { code, reason })
    }

    /// Run key work on a thread of its own, one piece at a time.
    async fn on_keychain<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self, &SecretStore) -> Result<T, AccessError> + Send + 'static,
    ) -> Result<T, AccessError> {
        let policy = self.clone();
        self.inner
            .secrets
            .blocking(move |secrets| {
                let _changing = lock(&policy.inner.changing_keys);
                work(&policy, secrets)
            })
            .await
            .map_err(|error| AccessError::unavailable(error.to_string()))?
    }

    fn remember(&self, id: &str, key: &str) -> KeyDigest {
        let digest = keys::digest(key);
        lock(&self.inner.verifiers).insert(id.to_owned(), digest);
        digest
    }

    fn known(&self, id: &str) -> Option<KeyDigest> {
        lock(&self.inner.verifiers).get(id).copied()
    }

    /// How many keys are being read from the secret store.
    #[cfg(test)]
    pub(super) fn reads_in_flight(&self) -> usize {
        lock(&self.inner.reading).len()
    }

    fn forget(&self, id: &str) {
        lock(&self.inner.verifiers).remove(id);
    }
}

/// What a caller is told; the owner sees the full reason in the snapshot.
const UNREADABLE: &str =
    "Pumas cannot read its saved access policy, so only the owner's local models are available";

const NO_ANSWER: &str = "the OS keychain did not answer in time (it may be waiting to be unlocked)";

fn key_record<'a>(
    document: &'a mut PolicyDocument,
    id: &str,
) -> Result<&'a mut EndpointKeyRecord, AccessError> {
    document
        .keys
        .iter_mut()
        .find(|key| key.id == id)
        // The text is not repeated: it could be a key instead of its id.
        .ok_or_else(|| AccessError::not_found("there is no endpoint key with this id"))
}

/// The record of a key that is not revoked.
fn current_key<'a>(
    document: &'a mut PolicyDocument,
    id: &str,
) -> Result<&'a mut EndpointKeyRecord, AccessError> {
    let record = key_record(document, id)?;
    if record.revoked_at.is_some() {
        return Err(AccessError::invalid(
            "this endpoint key was revoked; make a new one",
        ));
    }
    Ok(record)
}

fn label_of(what: &str, value: &str) -> Result<String, AccessError> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(AccessError::invalid(format!(
            "an endpoint key's {what} must be a line of text"
        )));
    }
    Ok(value.to_owned())
}

fn upsert(document: &mut PolicyDocument, request: GrantRequest) -> Result<Grant, AccessError> {
    let GrantRequest {
        principal,
        selector,
        operations,
        alias,
    } = request;
    if let Some(alias) = &alias {
        if document.grants.iter().any(|grant| {
            grant.principal == principal
                && grant.selector != selector
                && grant.alias.as_ref() == Some(alias)
        }) {
            return Err(AccessError::invalid(format!(
                "the name {alias:?} names more than one model; give each its own"
            )));
        }
    }
    if let Some(grant) = document
        .grants
        .iter_mut()
        .find(|grant| grant.principal == principal && grant.selector == selector)
    {
        grant.operations = operations;
        grant.alias = alias;
        return Ok(grant.clone());
    }
    let grant = Grant {
        id: format!("grant-{}", keys::random_id()),
        principal,
        selector,
        operations,
        alias,
        created_at: Some(now()),
    };
    document.grants.push(grant.clone());
    Ok(grant)
}

/// The built-in grant.
fn owner_local_grant() -> Grant {
    Grant {
        id: OWNER_LOCAL_GRANT.into(),
        principal: Principal::Owner,
        selector: ModelSelector::AllLocal {},
        operations: None,
        alias: None,
        created_at: None,
    }
}
