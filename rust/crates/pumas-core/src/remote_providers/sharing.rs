//! A provider whose models the owner shares through a connector (ADR 0018
//! section 6): what the owner accepts for it, and where its requests go.

use url::Url;

use super::service::{base_url, is_on, now_text, NoticeView, RemoteProviders};
use super::settings::{version_of, ProviderSettings};
use crate::connectors::settings::NoticeAcceptance;
use crate::plugins::remote_provider::RemoteProviderManifest;

/// The connector that models are shared through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedWith {
    /// Its plugin id.
    pub id: String,
    /// Its network, as the owner knows it.
    pub network: String,
}

/// What sharing a provider's models depends on, besides each model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharingProvider {
    pub id: String,
    pub name: String,
    pub is_on: bool,
    pub notice: NoticeView,
    /// The network whose members run its models, when one does.
    pub shared_network: Option<String>,
    /// The owner entered another address than the provider's own.
    pub is_elsewhere: bool,
    /// The host its requests go to.
    pub host: Option<String>,
}

const NOTICE_REVISION: u32 = 1;

/// What the owner accepts before strangers can use a provider's models.
fn lines(manifest: &RemoteProviderManifest, with: &SharedWith) -> Vec<String> {
    let (provider, network) = (&manifest.display_name, &with.network);
    vec![
        format!(
            "People you do not know can send prompts through {network} to the {provider} models \
             that you share. {provider} receives those prompts under your account."
        ),
        format!(
            "You pay {provider} for them, and to {provider} you are the one who answers for \
             what they ask."
        ),
        format!(
            "{provider} can limit or close your account for what is sent under it. Their \
             requests also count toward its rate limits."
        ),
        format!(
            "Many providers forbid sharing or reselling access. Pumas has not checked whether \
             {provider} allows it: read its terms first."
        ),
    ]
}

fn version(manifest: &RemoteProviderManifest, with: &SharedWith) -> String {
    version_of(NOTICE_REVISION, manifest, &lines(manifest, with))
}

/// Remember that the owner accepts the notice, or why not.
pub(super) fn accept(
    manifest: &RemoteProviderManifest,
    settings: &mut ProviderSettings,
    with: &SharedWith,
    accepted: &str,
) -> Result<(), String> {
    if accepted != version(manifest, with) {
        return Err(format!(
            "the notice about sharing {}'s models has changed since it was shown; read it again \
             and accept it",
            manifest.display_name
        ));
    }
    let acceptance = NoticeAcceptance {
        version: accepted.to_owned(),
        accepted_at: now_text(),
    };
    settings.sharing_notices.insert(with.id.clone(), acceptance);
    Ok(())
}

impl RemoteProviders {
    /// What sharing the models of provider `id` through `with` depends on.
    /// `None`: Pumas has no such provider, or cannot read its settings.
    pub fn sharing(&self, id: &str, with: &SharedWith) -> Option<SharingProvider> {
        let provider = self.provider(id).ok()?;
        let manifest = &provider.manifest;
        let state = provider.lock();
        let settings = state.settings.as_ref().ok()?;
        let version = version(manifest, with);
        let accepted = settings
            .sharing_notices
            .get(&with.id)
            .filter(|notice| notice.version == version);
        let address = base_url(manifest, settings);
        Some(SharingProvider {
            id: manifest.id.clone(),
            name: manifest.display_name.clone(),
            is_on: is_on(manifest, settings),
            notice: NoticeView {
                lines: lines(manifest, with),
                terms_url: manifest.remote.terms.clone(),
                privacy_policy_url: manifest.remote.privacy_policy.clone(),
                accepted: accepted.is_some(),
                accepted_at: accepted.map(|notice| notice.accepted_at.clone()),
                version,
            },
            shared_network: manifest.remote.shared_network.clone(),
            is_elsewhere: address != manifest.remote.base_url,
            host: Url::parse(address)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned)),
        })
    }

    /// The same for every provider.
    pub fn sharing_all(&self, with: &SharedWith) -> Vec<SharingProvider> {
        self.ids().filter_map(|id| self.sharing(id, with)).collect()
    }
}

/// Whether `host` is `site` or a name below it.
pub fn same_site(host: &str, site: &str) -> bool {
    let plain = |name: &str| name.trim_end_matches('.').to_ascii_lowercase();
    let (host, site) = (plain(host), plain(site));
    host == site
        || host
            .strip_suffix(&site)
            .is_some_and(|name| !site.is_empty() && name.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_site_holds_the_names_below_it_and_no_others() {
        for (host, site, same) in [
            ("communitytokens.org", "communitytokens.org", true),
            ("Gateway.CommunityTokens.org.", "communitytokens.org", true),
            ("notcommunitytokens.org", "communitytokens.org", false),
            ("communitytokens.org.example", "communitytokens.org", false),
            ("example.org", "", false),
        ] {
            assert_eq!(same_site(host, site), same, "{host} {site}");
        }
    }
}
