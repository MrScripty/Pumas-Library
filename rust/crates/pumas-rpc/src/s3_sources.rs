//! Saved S3 source commands. The core owns validation, configuration storage
//! and the OS keychain; this adapter only decodes and projects results.
use crate::{
    contract::{
        PublicError, RpcCommand, S3AddressingWire, S3CredentialParams, S3ImportOutcome,
        S3PrefixCredentialsWire, S3PrefixImportParams, S3SourceImportParams, S3SourcesOutcome,
    },
    server::AppState,
};
use pumas_library::{
    PumasError, Result, S3SecretUpdate, S3SourceAddressing, S3SourceConfig, S3SourceCredentialMode,
};

fn rejected(error: &PumasError) -> S3SourcesOutcome {
    S3SourcesOutcome::Rejected {
        error: PublicError::from_pumas(error),
    }
}

fn decode_config(
    value: serde_json::Value,
) -> std::result::Result<S3SourceConfig, S3SourcesOutcome> {
    serde_json::from_value(value).map_err(|_| S3SourcesOutcome::Rejected {
        error: PublicError::invalid_params_because(
            "`config` must be {name, uri, endpoint?, region?, addressing?, allow_loopback_http?, credentials: {mode, profile?}} with no other fields",
        ),
    })
}

fn secret(
    credentials: Option<S3CredentialParams>,
) -> std::result::Result<Option<pumas_library::S3SourceSecret>, S3SourcesOutcome> {
    credentials
        .map(S3CredentialParams::into_source_secret)
        .transpose()
        .map_err(|error| S3SourcesOutcome::Rejected { error })
}

fn project<T: serde::Serialize>(value: &T) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

pub(crate) async fn dispatch(state: &AppState, command: RpcCommand) -> S3SourcesOutcome {
    match command {
        RpcCommand::ListS3Sources => {
            let listed = state.api.list_s3_sources().await;
            let keychain = state.api.s3_keychain_status().await;
            match (listed, keychain) {
                (Ok(sources), Ok(keychain)) => S3SourcesOutcome::Listed {
                    sources: project(&sources),
                    keychain: project(&keychain),
                },
                (Err(error), _) | (_, Err(error)) => rejected(&error),
            }
        }
        RpcCommand::CreateS3Source { request } => {
            let request = *request;
            let config = match decode_config(request.config) {
                Ok(config) => config,
                Err(outcome) => return outcome,
            };
            let secret = match secret(request.credentials) {
                Ok(secret) => secret,
                Err(outcome) => return outcome,
            };
            match state.api.create_s3_source(config, secret).await {
                Ok(source) => S3SourcesOutcome::Saved {
                    source: project(&source),
                },
                Err(error) => rejected(&error),
            }
        }
        RpcCommand::UpdateS3Source { request } => {
            let request = *request;
            let config = match decode_config(request.config) {
                Ok(config) => config,
                Err(outcome) => return outcome,
            };
            let update = match secret(request.credentials) {
                Ok(Some(secret)) => S3SecretUpdate::Replace(secret),
                Ok(None) => S3SecretUpdate::Keep,
                Err(outcome) => return outcome,
            };
            match state
                .api
                .update_s3_source(&request.id, config, update)
                .await
            {
                Ok(source) => S3SourcesOutcome::Saved {
                    source: project(&source),
                },
                Err(error) => rejected(&error),
            }
        }
        RpcCommand::DeleteS3Source { id } => match state.api.delete_s3_source(&id).await {
            Ok(deleted) => S3SourcesOutcome::Deleted { deleted },
            Err(error) => rejected(&error),
        },
        _ => S3SourcesOutcome::Unavailable,
    }
}

/// Import from a saved source: its configuration, and for keychain sources its
/// credentials read from the OS keychain for this one import, feed the same
/// admission as `start_s3_prefix_import`.
pub(crate) async fn start_import(
    state: &AppState,
    request: S3SourceImportParams,
) -> Result<S3ImportOutcome> {
    let (config, secret) = match state.api.s3_source_for_import(&request.source_id).await {
        Ok(found) => found,
        Err(error) => {
            return Ok(S3ImportOutcome::Rejected {
                error: PublicError::from_pumas(&error),
            })
        }
    };
    let credentials = match (config.credentials, secret) {
        (S3SourceCredentialMode::Anonymous, _) => S3PrefixCredentialsWire::Anonymous,
        (S3SourceCredentialMode::DefaultChain, _) => S3PrefixCredentialsWire::DefaultChain,
        (S3SourceCredentialMode::Profile { profile }, _) => {
            S3PrefixCredentialsWire::Profile { profile }
        }
        (S3SourceCredentialMode::Keychain, Some(secret)) => {
            S3PrefixCredentialsWire::Explicit(S3CredentialParams::from_source_secret(secret))
        }
        (S3SourceCredentialMode::Keychain, None) => {
            return Ok(S3ImportOutcome::Rejected {
                error: PublicError::invalid_params_because(
                    "the keychain holds no credentials for this source",
                ),
            })
        }
    };
    state.s3_imports.admit_prefix(S3PrefixImportParams {
        operation_id: request.operation_id,
        uri: config.uri,
        endpoint: config.endpoint,
        region: config.region,
        addressing: config.addressing.map(|addressing| match addressing {
            S3SourceAddressing::Path => S3AddressingWire::Path,
            S3SourceAddressing::VirtualHosted => S3AddressingWire::VirtualHosted,
        }),
        allow_loopback_http: config.allow_loopback_http,
        primary: request.primary,
        family: request.family,
        official_name: request.official_name,
        model_type: request.model_type,
        pipeline_tag: request.pipeline_tag,
        credentials,
    })
}
