//! Which running runtime `check_plugin_health` and `call_plugin_endpoint`
//! reach (ADR 0014 phase 1).
//!
//! These RPCs used to call `localhost:{defaultPort}`, which reaches whatever
//! listens on that port and nothing when a managed profile runs on another
//! one. They now reach, in order:
//!
//! 1. a worker this Pumas owns and observes running for one of the plugin's
//!    profiles: the default profile's when it is one of them, else the most
//!    recently started;
//! 2. otherwise the saved address of the plugin's default profile (the
//!    default runtime profile when it is one of the plugin's, else the
//!    plugin's only profile), when that address is on this machine;
//!
//! and otherwise report why there is nothing to reach.

use pumas_library::models::{
    RuntimeEndpointUrl, RuntimeLifecycleState, RuntimeProfileConfig, RuntimeProfileId,
};
use pumas_library::plugins::PluginId;
use pumas_library::runtime_profiles::OwnedRuntimeProfileObservation;

/// A runtime address a plugin RPC may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginTarget {
    pub profile_id: RuntimeProfileId,
    /// `scheme://host:port`, with no path.
    pub base_url: String,
}

/// Chooses the address a plugin RPC reaches, or says why there is none.
/// `observe` reports the owned worker of a profile, if any.
pub(crate) fn resolve_plugin_target(
    plugin: &str,
    provider: &PluginId,
    profiles: &[RuntimeProfileConfig],
    default_profile_id: Option<&RuntimeProfileId>,
    mut observe: impl FnMut(&RuntimeProfileId) -> Option<OwnedRuntimeProfileObservation>,
) -> Result<PluginTarget, String> {
    let own: Vec<&RuntimeProfileConfig> = profiles
        .iter()
        .filter(|profile| provider == &profile.provider)
        .collect();
    if own.is_empty() {
        return Err(format!(
            "{plugin} has no runtime profile; add one and start it to reach {plugin}"
        ));
    }

    let running = own
        .iter()
        .filter_map(|profile| {
            let observation = observe(&profile.profile_id)?;
            (observation.state == RuntimeLifecycleState::Running).then_some((*profile, observation))
        })
        .max_by_key(|(profile, observation)| {
            (
                default_profile_id == Some(&profile.profile_id),
                observation.generation,
            )
        });
    if let Some((profile, observation)) = running {
        return origin(&observation.endpoint_url)
            .map(|base_url| PluginTarget {
                profile_id: profile.profile_id.clone(),
                base_url,
            })
            .ok_or_else(|| {
                format!(
                    "{plugin} profile {} runs at {}, which is not a local address",
                    profile.profile_id.as_str(),
                    observation.endpoint_url.as_str()
                )
            });
    }

    // The plugin's default profile: the default runtime profile when it is
    // one of the plugin's, else the plugin's only profile.
    let default = default_profile_id
        .and_then(|id| own.iter().find(|profile| &profile.profile_id == id))
        .or(match own.as_slice() {
            [only] => Some(only),
            _ => None,
        });
    let Some(default) = default else {
        return Err(format!(
            "no {plugin} runtime is running, and with several {plugin} profiles none of them is \
             the default; start a {plugin} profile to reach {plugin}"
        ));
    };
    let saved = default.endpoint_url.clone().or_else(|| {
        default.port.and_then(|port| {
            RuntimeEndpointUrl::parse(format!("http://127.0.0.1:{}", port.value())).ok()
        })
    });
    let Some(saved) = saved else {
        return Err(format!(
            "no {plugin} runtime is running and its default profile {} saves no address",
            default.profile_id.as_str()
        ));
    };
    origin(&saved)
        .map(|base_url| PluginTarget {
            profile_id: default.profile_id.clone(),
            base_url,
        })
        .ok_or_else(|| {
            format!(
                "no {plugin} runtime is running here and the default profile {} points at {}, \
                 which is not a local address",
                default.profile_id.as_str(),
                saved.as_str()
            )
        })
}

/// `scheme://host:port` of a loopback URL; `None` for any other address.
fn origin(url: &RuntimeEndpointUrl) -> Option<String> {
    if !url.is_loopback() {
        return None;
    }
    let parsed = url::Url::parse(url.as_str()).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

#[cfg(test)]
#[path = "plugin_target_tests.rs"]
mod tests;
