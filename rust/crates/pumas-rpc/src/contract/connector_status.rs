//! The connector supervisor's wire shapes (ADR 0017 sections 3, 5 and 6):
//! each connector's status, the JSON-RPC parameters that change it, and the
//! outcomes they answer with. Every refusal carries a reason.

use serde::{Deserialize, Serialize};

/// A connector's state, from Pumas's closed set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ConnectorState {
    /// Not running; `missing` says what it waits for (empty only while a
    /// start is being prepared).
    Off {
        missing: Vec<ConnectorBlocker>,
    },
    Starting,
    /// Enrolment waits for the producer to type `confirm_code` on the
    /// network's page before `expires_at`.
    AwaitingConfirmation {
        confirm_code: String,
        expires_at: String,
    },
    Online,
    /// Online, with shared calls refused for now.
    Paused {
        reason: ConnectorPauseReason,
    },
    /// The connector reconnects to its network, or Pumas restarts it after
    /// an unexpected exit, in `retry_in_ms`.
    Reconnecting {
        #[serde(skip_serializing_if = "Option::is_none")]
        retry_in_ms: Option<u64>,
        /// Why: the connector's reason the connection ended (such as the
        /// network's operator switching the box off), or why it exited.
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The network refused the box token; `reason` says what to do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        token_refused: bool,
    },
    /// Draining or aborting; `waiting_on` lists what the stop waits for.
    Stopping {
        waiting_on: Vec<String>,
    },
    /// Stopped without error. `complete` is false when shared calls were
    /// cut off (an abort, or a drain the connector timed out).
    Stopped {
        reason: String,
        complete: bool,
    },
    Failed {
        reason: String,
        /// The network refused the box token; `reason` says what to do.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        token_refused: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorPauseReason {
    OwnerActive,
}

/// One condition a connector waits for before it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorBlocker {
    code: ConnectorBlockerCode,
    reason: String,
    /// Enrolling is refused too while this is missing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    blocks_enrolment: bool,
}

impl ConnectorBlocker {
    pub(crate) fn new(code: ConnectorBlockerCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
            blocks_enrolment: false,
        }
    }

    pub(crate) fn blocking_enrolment(mut self) -> Self {
        self.blocks_enrolment = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorBlockerCode {
    HostUnsupported,
    NotInstalled,
    NoticeNotAccepted,
    SharingOff,
    NotEnrolled,
    NoEndpointAllowed,
    /// The last run ended in a way that is not restarted; a settings change
    /// tries again.
    Held,
}

/// A page of the connector's network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorLink {
    pub(crate) label: String,
    /// An http or https address.
    pub(crate) url: String,
}

/// One install of the connector's program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorBuild {
    /// `development`, `release` or `download`.
    pub(crate) source: String,
    /// What to call it: the version it answered, or for a program that was
    /// never asked, its commit and ref.
    pub(crate) label: String,
    pub(crate) sha256: String,
    pub(crate) built_at: String,
}

/// The connector's install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ConnectorInstall {
    NotInstalled,
    Installing {
        stage: String,
        /// The stage's place in the build, counting from 1.
        step: u32,
        /// How many stages the build has.
        steps: u32,
        /// The kind of source it installs from: `development`, `release` or
        /// `download`.
        source: String,
        /// The commit of the build that keeps running meanwhile, when one
        /// is installed and it has a commit.
        #[serde(skip_serializing_if = "Option::is_none")]
        installed_commit: Option<String>,
        /// The install that stays until the new one works, when there is
        /// one.
        #[serde(skip_serializing_if = "Option::is_none")]
        installed: Option<ConnectorBuild>,
    },
    Installed {
        /// `development` for a build from a repository ref, `release` for a
        /// published release (`git_ref` is then its tag and `go_version`
        /// empty), `download` for a ready-made program from the publisher's
        /// site (`url`; `repo`, `git_ref`, `commit` and `go_version` are
        /// then empty).
        source: String,
        repo: String,
        git_ref: String,
        commit: String,
        go_version: String,
        sha256: String,
        built_at: String,
        /// What to call it (see [`ConnectorBuild`]).
        label: String,
        /// The version the program answered; absent when Pumas never asked
        /// it (an install of Pumas 0.9).
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        /// Where a download came from.
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    Failed {
        stage: String,
        reason: String,
        /// The kind of source that failed; absent when the install on disk
        /// could not be read.
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        /// The commit of the build that still runs, when one is installed
        /// and it has a commit.
        #[serde(skip_serializing_if = "Option::is_none")]
        installed_commit: Option<String>,
        /// The install that still runs, when there is one.
        #[serde(skip_serializing_if = "Option::is_none")]
        installed: Option<ConnectorBuild>,
    },
}

/// The box's enrolment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum ConnectorEnrolment {
    NotEnrolled,
    Enrolling {
        #[serde(skip_serializing_if = "Option::is_none")]
        confirm_code: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        expires_at: Option<String>,
    },
    Enrolled {
        server: String,
        box_name: String,
        enrolled_at: String,
        /// `keychain`, or `session` when the store failed after enrolment:
        /// sharing then ends when Pumas stops.
        token: ConnectorTokenPlace,
        #[serde(skip_serializing_if = "Option::is_none")]
        token_reason: Option<String>,
    },
    Failed {
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorTokenPlace {
    Keychain,
    Session,
}

/// The owner's sharing policy and what can be picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorPolicy {
    /// The notice version the owner must accept now.
    notice_version: String,
    /// The version accepted, and when; absent until accepted.
    #[serde(skip_serializing_if = "Option::is_none")]
    notice_accepted: Option<ConnectorNoticeAcceptance>,
    /// Whether the accepted notice is the current one.
    notice_current: bool,
    sharing: bool,
    picked_models: Vec<ConnectorPickedModel>,
    /// The cloud models the owner shares, with whether each is offered now.
    /// Absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    picked_cloud_models: Vec<ConnectorPickedCloudModel>,
    allowed_endpoints: Vec<String>,
    /// Every endpoint with whether the owner can allow it, and why not.
    endpoints: Vec<ConnectorEndpointEligibility>,
    /// Models served now that can be picked.
    served_models: Vec<ConnectorServedModel>,
    /// Every library model with whether it can be picked, and why not.
    models: Vec<ConnectorModelEligibility>,
    allow_tools: bool,
    vouched_only: bool,
    /// Calls the connector takes at once. While it runs, the value it was
    /// launched with (a model load or unload does not change it); otherwise
    /// what the next launch takes: the largest capacity among the models
    /// shared now, within the connector's maximum. Absent when none applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    slots: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorNoticeAcceptance {
    version: String,
    accepted_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorPickedModel {
    model_id: String,
    /// The name the network sees.
    alias: String,
    /// Whether a profile serves it now.
    served: bool,
}

/// Why a cloud model is not offered to a connector's network, for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct CloudSharingRefusal {
    pub(crate) code: CloudSharingCode,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum CloudSharingCode {
    /// No provider that is on lists it, or it is not shared for chat.
    UnknownModel,
    /// A request could come back to this machine or its own network.
    LeadsBack,
    NotTextChat,
    /// The price is not known, or a request has no largest size.
    CostUnknown,
    /// The owner has not accepted the provider's notice for this connector.
    NoticeNotAccepted,
    /// No budget in US dollars is for the connector itself.
    NoBudget,
    /// One request can cost more than a whole budget.
    BudgetTooSmall,
    /// It is offered again when the budget resets.
    BudgetSpent,
    /// The provider or the model cannot be used for now.
    Unavailable,
}

/// A cloud model the owner shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorPickedCloudModel {
    /// `<provider id>:<the provider's model id>`.
    pub(crate) model_id: String,
    /// The name the network sees.
    pub(crate) alias: String,
    /// Whether the network can use it now, while the connector runs.
    pub(crate) offered: bool,
    /// Why it is not offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<CloudSharingRefusal>,
    /// The most that one request can cost, in US dollars.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) most_per_request: Option<String>,
}

/// Whether the owner can pick a library model, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorModelEligibility {
    model_id: String,
    eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorEndpointEligibility {
    endpoint: String,
    eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorServedModel {
    model_id: String,
    /// The name the network sees it by, when it is shared now.
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_as: Option<String>,
    /// Shareable endpoint names its capabilities give.
    endpoints: Vec<String>,
    /// Requests it serves at once, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    slots: Option<u32>,
}

/// Calls by endpoint and outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorCallCount {
    endpoint: String,
    outcome: String,
    count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorUsage {
    /// Shared calls that reached Pumas.
    calls: Vec<ConnectorCallCount>,
    /// Calls the connector refused before Pumas saw them, by endpoint.
    refused_by_connector: Vec<ConnectorCallCount>,
    tokens_in: u64,
    tokens_out: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorLastError {
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    /// Redacted.
    message: String,
    time: String,
}

/// Something the network said to this box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorNetworkNotice {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) code: Option<String>,
    /// The network's words, redacted. They may name a command that updates
    /// an install Pumas does not manage.
    pub(crate) message: String,
    /// Whether it is about an update. `install_connector` does that; nothing
    /// updates by itself.
    pub(crate) about_update: bool,
    pub(crate) time: String,
}

/// The engine the connector reported detecting (its listener) and the
/// capabilities it saw there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorEngine {
    /// As the connector reported it (an object such as `{"name": ...}`;
    /// a bare name becomes `{"name": ...}`), with each string redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) engine: Option<serde_json::Map<String, serde_json::Value>>,
    pub(crate) capabilities: Vec<String>,
}

/// One connector's status: `get_connector_status` and each
/// `/events/connector-updates` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorStatus {
    connector_id: String,
    /// The state and its fields, tagged by `state`.
    state: ConnectorState,
    install: ConnectorInstall,
    /// The install the current one replaced; `restore_connector_install`
    /// goes back to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_install: Option<ConnectorBuild>,
    enrolment: ConnectorEnrolment,
    policy: ConnectorPolicy,
    /// The listener URL while running (loopback only).
    #[serde(skip_serializing_if = "Option::is_none")]
    listener: Option<String>,
    /// Shared calls in flight at the listener.
    in_flight: u64,
    /// The engine and capabilities the connector reported detecting.
    #[serde(skip_serializing_if = "Option::is_none")]
    engine: Option<ConnectorEngine>,
    /// This session.
    session: ConnectorUsage,
    /// This enrolment, persisted as counts, including this session.
    totals: ConnectorUsage,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_error: Option<ConnectorLastError>,
    /// What the network said to this box since the connector last started.
    #[serde(skip_serializing_if = "Option::is_none")]
    network_notice: Option<ConnectorNetworkNotice>,
    /// Lines from the connector that did not decode.
    malformed_lines: u64,
    /// Event lines of a type the connector manifest does not map (a newer
    /// connector may add types); recorded, not an error.
    unknown_events: u64,
    /// What the stale-instance scan found at startup, if anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    reconciled: Option<String>,
    /// Why a running connector shares no model now (it starts with none and
    /// picks models up as they load), or before enrolment, what follows from
    /// having picked none.
    #[serde(skip_serializing_if = "Option::is_none")]
    shared_models_reason: Option<String>,
    /// Pages of the network to open in the browser: its website first, then
    /// those its plugin names. They are on the server this box is enrolled
    /// with, else on the default one. One about this box is there only once
    /// it is enrolled.
    links: Vec<ConnectorLink>,
}

/// The fields of a [`ConnectorStatus`], built by the supervisor.
pub(crate) struct ConnectorStatusParts {
    pub(crate) connector_id: String,
    pub(crate) state: ConnectorState,
    pub(crate) install: ConnectorInstall,
    pub(crate) previous_install: Option<ConnectorBuild>,
    pub(crate) enrolment: ConnectorEnrolment,
    pub(crate) policy: ConnectorPolicyParts,
    pub(crate) listener: Option<String>,
    pub(crate) in_flight: u64,
    pub(crate) engine: Option<ConnectorEngine>,
    pub(crate) session: ConnectorUsageParts,
    pub(crate) totals: ConnectorUsageParts,
    pub(crate) last_error: Option<(Option<String>, String, String)>,
    pub(crate) network_notice: Option<ConnectorNetworkNotice>,
    pub(crate) malformed_lines: u64,
    pub(crate) unknown_events: u64,
    pub(crate) reconciled: Option<String>,
    pub(crate) models_note: Option<String>,
    pub(crate) links: Vec<ConnectorLink>,
}

pub(crate) struct ConnectorPolicyParts {
    pub(crate) notice_version: String,
    pub(crate) notice_accepted: Option<(String, String)>,
    pub(crate) sharing: bool,
    /// `(model_id, alias, served)`.
    pub(crate) picked_models: Vec<(String, String, bool)>,
    pub(crate) picked_cloud_models: Vec<ConnectorPickedCloudModel>,
    pub(crate) allowed_endpoints: Vec<String>,
    /// `(endpoint, why not)`.
    pub(crate) endpoints: Vec<(String, Option<String>)>,
    /// `(model_id, shared_as, endpoints, slots)`.
    #[allow(clippy::type_complexity)]
    pub(crate) served_models: Vec<(String, Option<String>, Vec<String>, Option<u32>)>,
    /// `(model_id, why not)`.
    pub(crate) models: Vec<(String, Option<String>)>,
    pub(crate) allow_tools: bool,
    pub(crate) vouched_only: bool,
    pub(crate) slots: Option<u32>,
}

#[derive(Default)]
pub(crate) struct ConnectorUsageParts {
    /// `(endpoint, outcome, count)`.
    pub(crate) calls: Vec<(String, String, u64)>,
    /// `(endpoint, count)`.
    pub(crate) refused_by_connector: Vec<(String, u64)>,
    pub(crate) tokens_in: u64,
    pub(crate) tokens_out: u64,
}

impl From<ConnectorUsageParts> for ConnectorUsage {
    fn from(parts: ConnectorUsageParts) -> Self {
        Self {
            calls: parts
                .calls
                .into_iter()
                .map(|(endpoint, outcome, count)| ConnectorCallCount {
                    endpoint,
                    outcome,
                    count,
                })
                .collect(),
            refused_by_connector: parts
                .refused_by_connector
                .into_iter()
                .map(|(endpoint, count)| ConnectorCallCount {
                    endpoint,
                    outcome: "refused".into(),
                    count,
                })
                .collect(),
            tokens_in: parts.tokens_in,
            tokens_out: parts.tokens_out,
        }
    }
}

impl ConnectorStatus {
    /// The SHA-256 of the program that runs now, if one is installed.
    pub(crate) fn installed_sha256(&self) -> Option<&str> {
        match &self.install {
            ConnectorInstall::NotInstalled => None,
            ConnectorInstall::Installed { sha256, .. } => Some(sha256),
            ConnectorInstall::Installing { installed, .. }
            | ConnectorInstall::Failed { installed, .. } => {
                installed.as_ref().map(|build| build.sha256.as_str())
            }
        }
    }

    pub(crate) fn new(parts: ConnectorStatusParts) -> Self {
        let policy = parts.policy;
        Self {
            connector_id: parts.connector_id,
            state: parts.state,
            install: parts.install,
            previous_install: parts.previous_install,
            enrolment: parts.enrolment,
            policy: ConnectorPolicy {
                notice_current: policy
                    .notice_accepted
                    .as_ref()
                    .is_some_and(|(version, _)| *version == policy.notice_version),
                notice_version: policy.notice_version,
                notice_accepted: policy.notice_accepted.map(|(version, accepted_at)| {
                    ConnectorNoticeAcceptance {
                        version,
                        accepted_at,
                    }
                }),
                sharing: policy.sharing,
                picked_models: policy
                    .picked_models
                    .into_iter()
                    .map(|(model_id, alias, served)| ConnectorPickedModel {
                        model_id,
                        alias,
                        served,
                    })
                    .collect(),
                picked_cloud_models: policy.picked_cloud_models,
                allowed_endpoints: policy.allowed_endpoints,
                models: policy
                    .models
                    .into_iter()
                    .map(|(model_id, reason)| ConnectorModelEligibility {
                        model_id,
                        eligible: reason.is_none(),
                        reason,
                    })
                    .collect(),
                endpoints: policy
                    .endpoints
                    .into_iter()
                    .map(|(endpoint, reason)| ConnectorEndpointEligibility {
                        endpoint,
                        eligible: reason.is_none(),
                        reason,
                    })
                    .collect(),
                served_models: policy
                    .served_models
                    .into_iter()
                    .map(
                        |(model_id, shared_as, endpoints, slots)| ConnectorServedModel {
                            model_id,
                            shared_as,
                            endpoints,
                            slots,
                        },
                    )
                    .collect(),
                allow_tools: policy.allow_tools,
                vouched_only: policy.vouched_only,
                slots: policy.slots,
            },
            listener: parts.listener,
            in_flight: parts.in_flight,
            engine: parts.engine,
            session: parts.session.into(),
            totals: parts.totals.into(),
            last_error: parts
                .last_error
                .map(|(code, message, time)| ConnectorLastError {
                    code,
                    message,
                    time,
                }),
            network_notice: parts.network_notice,
            malformed_lines: parts.malformed_lines,
            unknown_events: parts.unknown_events,
            reconciled: parts.reconciled,
            shared_models_reason: parts.models_note,
            links: parts.links,
        }
    }
}

/// `get_connector_status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorStatusOutcome {
    success: bool,
    connectors: Vec<ConnectorStatus>,
}

impl ConnectorStatusOutcome {
    pub(crate) fn new(connectors: Vec<ConnectorStatus>) -> Self {
        Self {
            success: true,
            connectors,
        }
    }
}

/// The answer of every connector command. A refusal has `success` false and
/// its `reason`; the status after the command is included either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorCommandOutcome {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<ConnectorStatus>,
}

impl ConnectorCommandOutcome {
    pub(crate) fn done(status: Option<ConnectorStatus>) -> Self {
        Self {
            success: true,
            reason: None,
            status,
        }
    }

    pub(crate) fn refused(reason: impl Into<String>, status: Option<ConnectorStatus>) -> Self {
        Self {
            success: false,
            reason: Some(reason.into()),
            status,
        }
    }
}

/// Names one connector.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectorIdParams {
    pub(crate) connector_id: String,
}

/// `install_connector`: install from `source`, one of the descriptor's
/// `install_options`, or from the default one. The install that runs stays
/// until the new one has started and answered, and can be gone back to. A
/// source with releases takes the release `version` (a tag); without one it
/// installs the newest full release, else the newest prerelease.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallConnectorParams {
    pub(crate) connector_id: String,
    #[serde(default)]
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) source: Option<String>,
}

/// `list_connector_versions`: what this host's default source offers now.
/// Only this call asks the source; Pumas never does by itself.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectorVersionsParams {
    pub(crate) connector_id: String,
    /// Ask GitHub again rather than answer from the cached listing. A
    /// download site is always asked.
    #[serde(default)]
    pub(crate) force_refresh: bool,
}

/// The answer of `list_connector_versions`: the listing, or a refusal with
/// its reason.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum ConnectorVersionsOutcome {
    Listed(ConnectorVersionsListing),
    Refused(Box<ConnectorCommandOutcome>),
}

/// Every published release, prereleases included, newest first. A release
/// this host cannot install carries its `unavailable_reason`.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorVersionsListing {
    pub(crate) success: bool,
    pub(crate) versions: Vec<pumas_library::models::VersionReleaseInfo>,
    /// Why the host variant is not offered (it is `planned`), or why it has
    /// no versions to choose (it builds from source, or its site offers only
    /// the newest); null when its releases install here.
    pub(crate) reason: Option<String>,
    /// What a download site offers now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) offered: Option<ConnectorOffer>,
}

/// The program a download site offers now.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorOffer {
    /// The source to pass to `install_connector`.
    pub(crate) source: String,
    /// The version the site names it, if it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    pub(crate) sha256: String,
    pub(crate) url: String,
    /// Whether it is the program that is installed now, by SHA-256.
    pub(crate) installed: bool,
}

/// `get_connector_status`: one connector, or all when absent.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectorStatusParams {
    #[serde(default)]
    pub(crate) connector_id: Option<String>,
}

/// `start_connector_enrollment`. Without `Debug`: it carries a code.
#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct StartConnectorEnrollmentParams {
    pub(crate) connector_id: String,
    /// The one-time code the connector's network issues, from the page its
    /// descriptor names as `network.enroll_url`, or the whole command that
    /// page shows, which is read and never run. The name is historical; the
    /// code fills the manifest's `{invite_code}` template variable.
    pub(crate) invite_code: String,
    /// Another gateway, where the network allows it; the default otherwise.
    /// A command that names another one is refused until it is given here
    /// too, so that its server is seen before it is used.
    #[serde(default)]
    pub(crate) server: Option<String>,
}

/// `read_connector_enrollment_code`: what
/// `start_connector_enrollment` would make of the same text. Nothing is sent
/// to the network and nothing is kept.
#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadConnectorEnrollmentCodeParams {
    pub(crate) connector_id: String,
    pub(crate) invite_code: String,
    #[serde(default)]
    pub(crate) server: Option<String>,
}

/// The answer of `read_connector_enrollment_code`. It never repeats the code.
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorEnrollmentCodeOutcome {
    pub(crate) success: bool,
    /// Why it cannot enrol, such as another code of the network's.
    pub(crate) reason: Option<String>,
    /// The reason is about the `server` that was passed, not the code.
    pub(crate) server_refused: bool,
    /// It is a whole command, of which only the code and server are used.
    pub(crate) command: bool,
    /// The server the command names, when it is not the default one. Pass it
    /// as `server` to use it.
    pub(crate) server: Option<String>,
}

/// `accept_connector_notice`: the version shown to the owner.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct AcceptConnectorNoticeParams {
    pub(crate) connector_id: String,
    pub(crate) version: String,
}

/// `set_connector_sharing`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetConnectorSharingParams {
    pub(crate) connector_id: String,
    pub(crate) enabled: bool,
    /// When turning off: stop at once instead of draining shared calls.
    #[serde(default)]
    pub(crate) abort: bool,
}

/// A model to share and, optionally, the name the network sees.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct ConnectorModelPick {
    pub(crate) model_id: String,
    #[serde(default)]
    pub(crate) alias: Option<String>,
}

/// `list_connector_cloud_models`: the cloud models the owner can share
/// through a connector, and what each provider needs first.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorCloudModelsOutcome {
    pub(crate) success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    /// Every provider that is on.
    pub(crate) providers: Vec<ConnectorCloudProvider>,
    /// The models of the providers that are not refused.
    pub(crate) models: Vec<ConnectorCloudModel>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorCloudProvider {
    pub(crate) provider_id: String,
    pub(crate) name: String,
    /// What the owner accepts before a model of the provider is shared
    /// (`accept_sharing_notice` of `set_remote_provider`).
    pub(crate) notice: pumas_library::remote_providers::NoticeView,
    /// Why no model of the provider can be shared, whatever the owner sets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refused: Option<String>,
    /// Which budget the owner still has to set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) budget_missing: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ConnectorCloudModel {
    pub(crate) model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    pub(crate) provider_id: String,
    /// Whether it can be shared once its provider has all it needs.
    pub(crate) eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<CloudSharingRefusal>,
    /// The most that one request can cost, in US dollars.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) most_per_request: Option<String>,
}

/// `set_connector_policy`: each field present replaces that part.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub(crate) struct SetConnectorPolicyParams {
    pub(crate) connector_id: String,
    #[serde(default)]
    pub(crate) picked_models: Option<Vec<ConnectorModelPick>>,
    /// The cloud models, by their ids; `picked_models` holds library models.
    #[serde(default)]
    pub(crate) picked_cloud_models: Option<Vec<ConnectorModelPick>>,
    #[serde(default)]
    pub(crate) allowed_endpoints: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) allow_tools: Option<bool>,
    #[serde(default)]
    pub(crate) vouched_only: Option<bool>,
}
