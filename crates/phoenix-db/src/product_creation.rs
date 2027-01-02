#![allow(clippy::missing_errors_doc)]

use super::*;
use crate::FederationConversationAuthority;
use phoenix_core::domain::instance_identity::InstanceId;
use phoenix_core::domain::product_conversation::ProductConversationId;
pub use phoenix_core::domain::product_creation::{
    ProductCreationProvisioningStage, ProductCreationWorkspace,
};
use phoenix_core::llm_language::LlmLanguage;
use sqlx::SqliteConnection;

mod initial_execution;
pub(crate) mod input_custody;
#[cfg(unix)]
pub(crate) mod workspace_preparation;
pub(crate) use initial_execution::record_initial_execution_receipt_tx;
pub use initial_execution::ProductCreationInitialExecution;

const PROJECT_CREATION_ID_FENCED_SQL: &str = "SELECT EXISTS(SELECT 1 FROM project_paused_settlements WHERE request_id=?1 AND successor_request_id IS NOT NULL) OR EXISTS(SELECT 1 FROM deleted_managed_project_requests WHERE request_id=?1) OR EXISTS(SELECT 1 FROM project_paused_settlements WHERE successor_request_id=?1)";

const PRODUCT_CREATION_MAX_ATTEMPTS: i64 = 4;
const PRODUCT_CREATION_RETRY_DELAYS_SECONDS: [i64; 3] = [2, 10, 30];
pub const PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS: i64 = 4;

enum ProductCreationCommit {
    Normal,
    #[cfg(test)]
    LoseAcknowledgement,
}

impl ProductCreationCommit {
    async fn execute(self, tx: sqlx::Transaction<'_, sqlx::Sqlite>) -> DbResult<()> {
        tx.commit().await?;
        match self {
            Self::Normal => Ok(()),
            #[cfg(test)]
            Self::LoseAcknowledgement => Err(sqlx::Error::WorkerCrashed.into()),
        }
    }
}

enum ProjectOptionAuthority<'a> {
    Coordinator(&'a str),
    Federation(&'a FederationConversationAuthority),
}

fn unix_micros_now() -> i64 {
    phoenix_time::utc_now().timestamp_micros()
}

fn datetime_to_unix_micros(value: DateTime<Utc>) -> i64 {
    value.timestamp_micros()
}

fn classify_delivery_begin_error(error: sqlx::Error) -> DbError {
    if matches!(&error, sqlx::Error::Database(database)
        if database.code().and_then(|code| code.parse::<i32>().ok()).is_some_and(|code| code & 0xff == 5))
    {
        DbError::ProductCreationDeliveryBeginBusy
    } else {
        DbError::Sqlx(error)
    }
}

fn unix_micros_to_datetime(value: i64) -> Result<DateTime<Utc>, sqlx::Error> {
    DateTime::<Utc>::from_timestamp_micros(value).ok_or_else(|| {
        sqlx::Error::Decode(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid unix micros timestamp: {value}"),
        )))
    })
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
pub struct ProjectBrowserRoot {
    pub ordinal: i64,
    pub label: String,
    pub path: std::path::PathBuf,
    pub identity: String,
    pub git_checkout: bool,
}

#[cfg(unix)]
impl ProjectBrowserRoot {
    fn new(
        ordinal: i64,
        name_from: &std::path::Path,
        path: std::path::PathBuf,
        identity: String,
        shared: bool,
    ) -> Self {
        let name = name_from
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.contains(['/', '\\']) && !name.chars().any(char::is_control))
            .unwrap_or("Directory");
        let kind = if shared { "Shared" } else { "Checkout" };
        Self {
            ordinal,
            label: format!("{kind} {} · {name}", ordinal + 1),
            path,
            identity,
            git_checkout: !shared,
        }
    }
}

#[cfg(all(unix, test))]
#[test]
fn project_browser_labels_disambiguate_equal_basenames() {
    use std::path::Path;
    let root = |ordinal, path: &str, shared| {
        ProjectBrowserRoot::new(ordinal, Path::new(path), path.into(), "1:2".into(), shared)
    };
    assert_eq!(
        root(0, "/one/checkout", false).label,
        "Checkout 1 · checkout"
    );
    assert_eq!(
        root(1, "/two/checkout", false).label,
        "Checkout 2 · checkout"
    );
    assert_eq!(
        root(2, "/three/checkout", true).label,
        "Shared 3 · checkout"
    );
}

#[cfg(unix)]
#[derive(Debug)]
pub enum ManagedProjectRoot {
    Checkout {
        ordinal: i64,
        source: std::path::PathBuf,
        identity: crate::project_root_observation::CheckoutIdentity,
    },
    Shared {
        ordinal: i64,
        source: std::path::PathBuf,
        identity: String,
    },
}

#[cfg(unix)]
impl ManagedProjectRoot {
    #[must_use]
    pub fn ordinal(&self) -> i64 {
        match self {
            Self::Checkout { ordinal, .. } | Self::Shared { ordinal, .. } => *ordinal,
        }
    }

    #[must_use]
    pub fn exposure(&self) -> String {
        match self {
            Self::Checkout { ordinal, .. } => format!("{ordinal}-managed"),
            Self::Shared { ordinal, .. } => format!("{ordinal}-shared"),
        }
    }
}

#[cfg(unix)]
#[derive(Debug)]
pub struct ManagedProjectPlan {
    roots: Vec<ManagedProjectRoot>,
}

#[cfg(unix)]
impl ManagedProjectPlan {
    #[must_use]
    pub fn roots(&self) -> &[ManagedProjectRoot] {
        &self.roots
    }

    #[must_use]
    pub fn shared(&self) -> Option<&ManagedProjectRoot> {
        self.roots
            .iter()
            .find(|root| matches!(root, ManagedProjectRoot::Shared { .. }))
    }
}

fn validate_project_checkout_names(
    capture: &crate::project_root_observation::ValidatedProjectCapture,
) -> DbResult<()> {
    let roots = capture.roots();
    for (index, (kind, _, resolved, _, _)) in roots.iter().enumerate() {
        if kind != "git_checkout" {
            continue;
        }
        let name = std::path::Path::new(resolved).file_name();
        if let Some((other_index, (other_kind, _, _, _, _))) =
            roots
                .iter()
                .enumerate()
                .find(|(other_index, (_, _, other, _, _))| {
                    *other_index != index && std::path::Path::new(other).file_name() == name
                })
        {
            let conflict = if other_kind == "directory" {
                "shared folder".to_owned()
            } else {
                format!("checkout {}", other_index + 1)
            };
            return Err(DbError::ProductCreationIntentInvalid(format!("Project checkout {} and {conflict} have the same final folder name after following links. Edit the Project to use distinct final folder names, including after following links.", index + 1)));
        }
    }
    Ok(())
}

pub struct ProductCreationAdmittedCleanupEvidence {
    pub source: Option<(String, crate::project_root_observation::CheckoutIdentity)>,
    pub target: Option<crate::project_root_observation::CheckoutIdentity>,
}

pub struct ProjectCreationPhysicalEvidence<'a> {
    pub ownership_token: &'a str,
    pub exact_checkout_oid: &'a str,
    pub checkout_identity: &'a str,
    pub registration_identity: &'a str,
    pub common_identity: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProductCreationImage {
    pub media_type: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalSqliteText(Vec<u8>);

impl HistoricalSqliteText {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for HistoricalSqliteText {
    fn from(value: Vec<u8>) -> Self {
        Self(value)
    }
}

impl From<&str> for HistoricalSqliteText {
    fn from(value: &str) -> Self {
        Self(value.as_bytes().to_vec())
    }
}

impl serde::Serialize for HistoricalSqliteText {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match std::str::from_utf8(&self.0) {
            Ok(text) => serializer.serialize_str(text),
            Err(_) => serde::Serialize::serialize(&self.0, serializer),
        }
    }
}

#[allow(clippy::struct_field_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoricalInternalCreationOrigin {
    product_conversation_id: HistoricalSqliteText,
    transcript_id: HistoricalSqliteText,
    message_id: HistoricalSqliteText,
    tool_use_id: HistoricalSqliteText,
}

impl HistoricalInternalCreationOrigin {
    fn decoded(
        product_conversation_id: Vec<u8>,
        transcript_id: Vec<u8>,
        message_id: Vec<u8>,
        tool_use_id: Vec<u8>,
    ) -> Self {
        Self {
            product_conversation_id: product_conversation_id.into(),
            transcript_id: transcript_id.into(),
            message_id: message_id.into(),
            tool_use_id: tool_use_id.into(),
        }
    }

    #[must_use]
    pub fn product_conversation_id(&self) -> &[u8] {
        self.product_conversation_id.as_bytes()
    }

    #[must_use]
    pub fn transcript_id(&self) -> &[u8] {
        self.transcript_id.as_bytes()
    }

    #[must_use]
    pub fn message_id(&self) -> &[u8] {
        self.message_id.as_bytes()
    }

    #[must_use]
    pub fn tool_use_id(&self) -> &[u8] {
        self.tool_use_id.as_bytes()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductCreationOrigin {
    UnknownHistorical,
    HistoricalInternal(HistoricalInternalCreationOrigin),
    UserApi,
    SlackGateway {
        request_id: String,
    },
    InternalConversation {
        source_instance_id: InstanceId,
        product_conversation_id: ProductConversationId,
        transcript_id: String,
        source_call: phoenix_core::domain::db_schema::SourceToolCall,
    },
    FederatedConversation {
        source_instance_id: InstanceId,
        product_conversation_id: ProductConversationId,
        transcript_id: String,
        source_call: phoenix_core::domain::db_schema::SourceToolCall,
    },
}
#[derive(Clone, Copy)]
pub enum ProductCreationResolution<'a> {
    Existing(&'a ProductCreationJobRecord),
    New { default_llm_language: LlmLanguage },
}

impl ProductCreationOrigin {
    fn matches_retry_owner(&self, retry: &Self) -> bool {
        match (self, retry) {
            (
                Self::InternalConversation {
                    source_instance_id,
                    product_conversation_id,
                    transcript_id,
                    ..
                },
                Self::InternalConversation {
                    source_instance_id: retry_instance,
                    product_conversation_id: retry_product,
                    transcript_id: retry_transcript,
                    ..
                },
            )
            | (
                Self::FederatedConversation {
                    source_instance_id,
                    product_conversation_id,
                    transcript_id,
                    ..
                },
                Self::FederatedConversation {
                    source_instance_id: retry_instance,
                    product_conversation_id: retry_product,
                    transcript_id: retry_transcript,
                    ..
                },
            ) => {
                source_instance_id == retry_instance
                    && product_conversation_id == retry_product
                    && transcript_id == retry_transcript
            }
            _ => self == retry,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::UnknownHistorical => "unknown_historical",
            Self::HistoricalInternal(_) => "historical_internal",
            Self::UserApi => "user_api",
            Self::SlackGateway { .. } => "slack_gateway",
            Self::InternalConversation { .. } => "internal_conversation",
            Self::FederatedConversation { .. } => "federated_conversation",
        }
    }

    fn from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Self, sqlx::Error> {
        let kind: String = row.try_get("objective_origin")?;
        let instance: Option<String> = row.try_get("objective_source_instance_id")?;
        let slack: Option<String> = row.try_get("objective_slack_request_id")?;
        let bad = || sqlx::Error::Decode("invalid peer-qualified creation provenance".into());
        if kind == "historical_internal" {
            if instance.is_some() || slack.is_some() {
                return Err(bad());
            }
            let product: Option<Vec<u8>> =
                row.try_get("objective_source_product_conversation_id")?;
            let transcript: Option<Vec<u8>> = row.try_get("objective_source_transcript_id")?;
            let message: Option<Vec<u8>> = row.try_get("objective_source_message_id")?;
            let tool: Option<Vec<u8>> = row.try_get("objective_source_tool_use_id")?;
            let product = product.ok_or_else(bad)?;
            let transcript = transcript.ok_or_else(bad)?;
            let message = message.ok_or_else(bad)?;
            let tool = tool.ok_or_else(bad)?;
            let locators = [&product, &transcript, &message, &tool];
            if locators
                .iter()
                .all(|value| std::str::from_utf8(value).is_ok_and(valid_creation_locator))
                || !locators
                    .iter()
                    .all(|value| valid_legacy_creation_locator(value))
            {
                return Err(bad());
            }
            return Ok(Self::HistoricalInternal(
                HistoricalInternalCreationOrigin::decoded(product, transcript, message, tool),
            ));
        }
        let product: Option<String> = row.try_get("objective_source_product_conversation_id")?;
        let transcript: Option<String> = row.try_get("objective_source_transcript_id")?;
        let message: Option<String> = row.try_get("objective_source_message_id")?;
        let tool: Option<String> = row.try_get("objective_source_tool_use_id")?;
        let locators_complete = [&product, &transcript, &message, &tool]
            .into_iter()
            .all(|value| value.as_deref().is_some_and(valid_creation_locator));
        match kind.as_str() {
            "internal_conversation" | "federated_conversation" => {
                if slack.is_some() || !locators_complete {
                    return Err(bad());
                }
                let source_instance_id = instance
                    .ok_or_else(bad)?
                    .parse::<InstanceId>()
                    .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
                let product_conversation_id =
                    ProductConversationId::parse(product.ok_or_else(bad)?)
                        .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
                let transcript_id = transcript.ok_or_else(bad)?;
                let message_id = message.ok_or_else(bad)?;
                let tool_use_id = tool.ok_or_else(bad)?;
                let source_call = phoenix_core::domain::db_schema::SourceToolCall {
                    message_id,
                    tool_use_id,
                };
                if kind == "internal_conversation" {
                    Ok(Self::InternalConversation {
                        source_instance_id,
                        product_conversation_id,
                        transcript_id,
                        source_call,
                    })
                } else {
                    Ok(Self::FederatedConversation {
                        source_instance_id,
                        product_conversation_id,
                        transcript_id,
                        source_call,
                    })
                }
            }
            _ => {
                if instance.is_some()
                    || product.is_some()
                    || transcript.is_some()
                    || message.is_some()
                    || tool.is_some()
                {
                    return Err(bad());
                }
                match (kind.as_str(), slack) {
                    ("unknown_historical", None) => Ok(Self::UnknownHistorical),
                    ("user_api", None) => Ok(Self::UserApi),
                    ("slack_gateway", Some(request_id)) if !request_id.trim().is_empty() => {
                        Ok(Self::SlackGateway { request_id })
                    }
                    _ => Err(bad()),
                }
            }
        }
    }
    #[must_use]
    pub fn input_origin(&self) -> phoenix_core::domain::db_schema::InputOrigin {
        use phoenix_core::domain::db_schema::InputOrigin;
        match self {
            Self::UnknownHistorical | Self::HistoricalInternal(_) => InputOrigin::UnknownHistorical,
            Self::UserApi => InputOrigin::UserApi,
            Self::SlackGateway { request_id } => InputOrigin::SlackGateway {
                request_id: request_id.clone(),
            },
            Self::InternalConversation {
                product_conversation_id,
                transcript_id,
                source_call,
                ..
            } => InputOrigin::InternalConversation {
                product_conversation_id: product_conversation_id.clone(),
                transcript_id: transcript_id.clone(),
                source_call: Some(Box::new(source_call.clone())),
            },
            Self::FederatedConversation {
                source_instance_id,
                product_conversation_id,
                transcript_id,
                source_call,
            } => InputOrigin::RemoteCoordinator {
                instance_id: *source_instance_id,
                product_conversation_id: product_conversation_id.clone(),
                transcript_id: transcript_id.clone(),
                source_call: Some(Box::new(source_call.clone())),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationIntent<I = Vec<ProductCreationImage>> {
    pub cwd: String,
    pub objective: String,
    pub origin: ProductCreationOrigin,
    pub model: Option<String>,
    pub effort: Option<ModelEffort>,
    pub access_plan: Option<String>,
    pub workspace: ProductCreationWorkspace,
    pub llm_language: LlmLanguage,
    pub images: I,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct ImageReplayIdentity {
    ordinal: i64,
    media_type: String,
    data_sha256: String,
}

pub(crate) fn creation_image_data_sha256(data: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(64);
    for byte in Sha256::digest(data.as_bytes()) {
        write!(&mut encoded, "{byte:02X}").expect("writing to String cannot fail");
    }
    encoded
}

impl ImageReplayIdentity {
    fn of(ordinal: usize, image: &ProductCreationImage) -> Self {
        Self {
            ordinal: i64::try_from(ordinal).expect("bounded creation image count"),
            media_type: image.media_type.clone(),
            data_sha256: creation_image_data_sha256(&image.data),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredProductCreationImages {
    Live(Vec<ProductCreationImage>),
    Retired(Vec<ImageReplayIdentity>),
}

impl ProductCreationIntent<StoredProductCreationImages> {
    fn matches_retry(&self, retry: &ProductCreationIntent) -> bool {
        (self.origin.matches_retry_owner(&retry.origin)
            || matches!(
                (&self.origin, &retry.origin),
                (
                    ProductCreationOrigin::UnknownHistorical,
                    ProductCreationOrigin::UserApi
                )
            ))
            && self.cwd == retry.cwd
            && self.objective == retry.objective
            && self.model == retry.model
            && self.effort == retry.effort
            && self.access_plan == retry.access_plan
            && self.workspace == retry.workspace
            && self.llm_language == retry.llm_language
            && match &self.images {
                StoredProductCreationImages::Live(images) => images == &retry.images,
                StoredProductCreationImages::Retired(identity) => {
                    identity
                        == &retry
                            .images
                            .iter()
                            .enumerate()
                            .map(|(ordinal, image)| ImageReplayIdentity::of(ordinal, image))
                            .collect::<Vec<_>>()
                }
            }
    }

    pub fn live_intent(&self) -> Result<ProductCreationIntent, &'static str> {
        let StoredProductCreationImages::Live(images) = &self.images else {
            return Err("creation image payload has been retired");
        };
        Ok(ProductCreationIntent {
            cwd: self.cwd.clone(),
            objective: self.objective.clone(),
            origin: self.origin.clone(),
            model: self.model.clone(),
            effort: self.effort,
            access_plan: self.access_plan.clone(),
            workspace: self.workspace,
            llm_language: self.llm_language,
            images: images.clone(),
        })
    }
}

impl PartialEq<ProductCreationIntent> for ProductCreationIntent<StoredProductCreationImages> {
    fn eq(&self, other: &ProductCreationIntent) -> bool {
        self.origin == other.origin && self.matches_retry(other)
    }
}

fn workspace_from_row(row: &SqliteRow) -> Result<ProductCreationWorkspace, sqlx::Error> {
    let value = row.try_get::<String, _>("workspace")?;
    ProductCreationWorkspace::parse(&value).ok_or_else(|| {
        sqlx::Error::Decode(format!("invalid product creation workspace: {value}").into())
    })
}

fn provisioning_stage_from_row(
    row: &SqliteRow,
) -> Result<ProductCreationProvisioningStage, sqlx::Error> {
    use ProductCreationProvisioningStage as Stage;

    match row.try_get::<String, _>("provisioning_stage")?.as_str() {
        "validate_intent" => Ok(Stage::ValidateIntent),
        "resolve_repository" => Ok(Stage::ResolveRepository),
        "resolve_starting_pin" => Ok(Stage::ResolveStartingPin),
        "materialize_worktree" => Ok(Stage::MaterializeWorktree),
        "finalize_attachments" => Ok(Stage::FinalizeAttachments),
        "commit_metadata" => Ok(Stage::CommitMetadata),
        "bootstrap_initial_turn" => Ok(Stage::BootstrapInitialTurn),
        "finalize_publication" => Ok(Stage::FinalizePublication),
        value => Err(sqlx::Error::Decode(
            format!("invalid product creation stage: {value}").into(),
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationJobRecord {
    pub request_id: String,
    pub product_conversation_id: ProductConversationId,
    pub intent: ProductCreationIntent<StoredProductCreationImages>,
    pub status: String,
    pub provisioning_stage: ProductCreationProvisioningStage,
    pub stage_updated_at: DateTime<Utc>,
    pub accepted_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub attempt_count: i64,
    pub claim_generation: i64,
    pub claim_worker_id: Option<String>,
    pub claim_token: Option<String>,
    pub claim_lease_until: Option<DateTime<Utc>>,
    pub retry_at: Option<DateTime<Utc>>,
    pub delivery_attempt_count: i64,
    pub delivery_retry_at: Option<DateTime<Utc>>,
    pub pin_exact_checkout_oid: Option<String>,
    pub pin_logical_base: Option<String>,
    pub pin_freshness: Option<String>,
    pub staging_path: Option<String>,
    pub staging_repo_root: Option<String>,
    pub staging_exact_oid: Option<String>,
    pub published_product_id: Option<ProductConversationId>,
    pub published_conversation_id: Option<String>,
    pub last_error: Option<String>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub deletion_requested_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub enum ProductCreationPublicationRead {
    Available {
        conversation_id: String,
        aggregate: Box<ProductConversationAggregate>,
    },
    Historical {
        conversation_id: String,
    },
}

#[derive(Debug)]
pub struct PublicProductCreationStatusRead {
    pub has_supplied_preparation: bool,
    pub job: ProductCreationJobRecord,
    pub publication: Option<ProductCreationPublicationRead>,
}

#[derive(Debug)]
pub struct ProductCreationStatusRead {
    pub request_id: String,
    pub product_conversation_id: ProductConversationId,
    pub status: String,
    pub provisioning_stage: ProductCreationProvisioningStage,
    pub stage_updated_at: DateTime<Utc>,
    pub retry_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub publication: Option<ProductCreationPublicationRead>,
    pub initial_objective_execution: ProductCreationInitialExecution,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationRecoveryJobRecord {
    pub request_id: String,
    pub status: String,
    pub delivery_retryable: bool,
    pub has_supplied_preparation: bool,
    pub intent: ProductCreationIntent,
    pub published_product_conversation_id: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub last_error: Option<String>,
}

pub struct PausedProjectIntent<'a> {
    pub cwd: &'a str,
    pub objective: &'a str,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub llm_language: Option<&'a str>,
    pub access_plan: Option<&'a str>,
    pub workspace: &'a str,
    pub images: &'a [ProductCreationImage],
}

fn paused_project_intent_fingerprint(
    project_id: &str,
    expected_roots: &[(String, String)],
    intent: &PausedProjectIntent<'_>,
) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;

    fn field(hasher: &mut Sha256, value: Option<&str>) {
        if let Some(value) = value {
            hasher.update([1]);
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        } else {
            hasher.update([0]);
        }
    }

    let mut hasher = Sha256::new();
    field(&mut hasher, Some(project_id));
    field(&mut hasher, Some(intent.cwd));
    field(&mut hasher, Some(intent.objective));
    field(&mut hasher, intent.model);
    field(&mut hasher, intent.effort);
    field(&mut hasher, intent.llm_language);
    field(&mut hasher, intent.access_plan);
    field(&mut hasher, Some(intent.workspace));
    hasher.update((expected_roots.len() as u64).to_be_bytes());
    for (kind, location) in expected_roots {
        field(&mut hasher, Some(kind));
        field(&mut hasher, Some(location));
    }
    hasher.update((intent.images.len() as u64).to_be_bytes());
    for image in intent.images {
        field(&mut hasher, Some(&image.media_type));
        field(&mut hasher, Some(&image.data));
    }
    let mut fingerprint = String::with_capacity(64);
    for byte in hasher.finalize() {
        write!(&mut fingerprint, "{byte:02X}").expect("writing to String cannot fail");
    }
    fingerprint
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProjectSubmissionBinding {
    Proceed,
    Settled,
    Conflict,
}

#[derive(Debug)]
pub enum PausedProjectSettlement {
    Accepted(String),
    Successor(String),
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductCreationAcceptOutcome {
    Accepted(ProductCreationJobRecord),
    Replayed(ProductCreationJobRecord),
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductCreationPinOutcome {
    Pinned(ProductCreationJobRecord),
    Same(ProductCreationJobRecord),
    Conflict(ProductCreationJobRecord),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationClaim {
    pub worker_id: String,
    pub token: String,
    pub generation: i64,
    pub lease_until: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CreationAcceptanceEvidence {
    Exact,
    Absent,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedDeliverySettlement {
    Published,
    Exhausted,
    Ambiguous,
    ClaimLost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedProductCreationJob {
    pub job: ProductCreationJobRecord,
    pub claim: ProductCreationClaim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationCleanupClaim {
    pub worker_id: String,
    pub token: String,
    pub generation: i64,
    pub lease_until: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationResourceReservation {
    pub id: String,
    pub request_id: String,
    pub generation: i64,
    pub repository_identity: String,
    pub resource_identity: String,
    pub status: String,
    pub ownership_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductCreationResourceCleanupDisposition {
    Released,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationCleanupJob {
    pub job: ProductCreationJobRecord,
    pub claim: ProductCreationCleanupClaim,
    pub reservations: Vec<ProductCreationResourceReservation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductCreationGitPublicationFacts {
    pub exact_checkout_oid: String,
    pub repository_root: String,
}

#[derive(Debug, Clone)]
pub struct ProductCreationPublishInput {
    pub request_id: String,
    pub claim: ProductCreationClaim,
    pub conversation: Conversation,
    pub authority_kind: AuthorityKind,
    pub environment: EnvironmentContext,
    pub git_publication: Option<ProductCreationGitPublicationFacts>,
}

fn creation_source_instance_id(origin: &ProductCreationOrigin) -> Option<InstanceId> {
    match origin {
        ProductCreationOrigin::InternalConversation {
            source_instance_id, ..
        }
        | ProductCreationOrigin::FederatedConversation {
            source_instance_id, ..
        } => Some(*source_instance_id),
        ProductCreationOrigin::UnknownHistorical
        | ProductCreationOrigin::HistoricalInternal(_)
        | ProductCreationOrigin::UserApi
        | ProductCreationOrigin::SlackGateway { .. } => None,
    }
}

fn require_creation_read_owner(
    origin: &ProductCreationOrigin,
    authority: &FederationConversationAuthority,
) -> DbResult<()> {
    match origin {
        ProductCreationOrigin::FederatedConversation {
            source_instance_id, ..
        } if *source_instance_id == authority.caller_instance_id() => Ok(()),
        ProductCreationOrigin::UnknownHistorical
        | ProductCreationOrigin::HistoricalInternal(_)
        | ProductCreationOrigin::UserApi
        | ProductCreationOrigin::SlackGateway { .. }
        | ProductCreationOrigin::InternalConversation { .. }
        | ProductCreationOrigin::FederatedConversation { .. } => {
            Err(DbError::FederationSendAuthorityInactive)
        }
    }
}

fn require_creation_retry_owner(
    origin: &ProductCreationOrigin,
    local_instance_id: InstanceId,
    current_gc_transcript_id: Option<&str>,
    authority: Option<&FederationConversationAuthority>,
) -> DbResult<()> {
    if let Some(authority) = authority {
        return require_creation_read_owner(origin, authority)
            .map_err(|_| DbError::ProductCreationRequestConflict);
    }
    match origin {
        ProductCreationOrigin::FederatedConversation { .. }
        | ProductCreationOrigin::HistoricalInternal(_) => {
            Err(DbError::ProductCreationRequestConflict)
        }
        ProductCreationOrigin::InternalConversation {
            source_instance_id, ..
        } if current_gc_transcript_id.is_none() || *source_instance_id != local_instance_id => {
            Err(DbError::CurrentCoordinatorRequired)
        }
        ProductCreationOrigin::InternalConversation { .. }
        | ProductCreationOrigin::UnknownHistorical
        | ProductCreationOrigin::UserApi
        | ProductCreationOrigin::SlackGateway { .. } => Ok(()),
    }
}

fn valid_creation_locator(value: &str) -> bool {
    !value.trim().is_empty() && !value.contains('\0')
}

fn valid_legacy_creation_locator(value: &[u8]) -> bool {
    value
        .iter()
        .take_while(|byte| **byte != 0)
        .any(|byte| *byte != b' ')
}

async fn require_creation_origin_tx(
    conn: &mut SqliteConnection,
    local_instance_id: InstanceId,
    current_gc_transcript_id: Option<&str>,
    authority: Option<&FederationConversationAuthority>,
    origin: &ProductCreationOrigin,
) -> DbResult<()> {
    if let Some(authority) = authority {
        return match origin {
            ProductCreationOrigin::FederatedConversation {
                source_instance_id,
                product_conversation_id,
                transcript_id,
                source_call,
            } if *source_instance_id == authority.caller_instance_id()
                && *source_instance_id != local_instance_id
                && valid_creation_locator(product_conversation_id.as_str())
                && valid_creation_locator(transcript_id)
                && valid_creation_locator(&source_call.message_id)
                && valid_creation_locator(&source_call.tool_use_id) =>
            {
                Ok(())
            }
            ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::HistoricalInternal(_)
            | ProductCreationOrigin::UserApi
            | ProductCreationOrigin::SlackGateway { .. }
            | ProductCreationOrigin::InternalConversation { .. }
            | ProductCreationOrigin::FederatedConversation { .. } => {
                Err(DbError::CurrentCoordinatorRequired)
            }
        };
    }
    match (current_gc_transcript_id, origin) {
        (
            Some(caller),
            ProductCreationOrigin::InternalConversation {
                source_instance_id,
                product_conversation_id,
                transcript_id,
                source_call,
            },
        ) if *source_instance_id == local_instance_id
            && caller == transcript_id
            && valid_creation_locator(product_conversation_id.as_str())
            && valid_creation_locator(transcript_id)
            && valid_creation_locator(&source_call.message_id)
            && valid_creation_locator(&source_call.tool_use_id) =>
        {
            let owner: Option<String> = sqlx::query_scalar(
                "SELECT product_conversation_id FROM conversations WHERE id = ?1",
            )
            .bind(caller)
            .fetch_optional(conn)
            .await?;
            if owner.as_deref() == Some(product_conversation_id.as_str()) {
                Ok(())
            } else {
                Err(DbError::CurrentCoordinatorRequired)
            }
        }
        (
            None,
            ProductCreationOrigin::UserApi
            | ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::SlackGateway { .. },
        ) => Ok(()),
        (None, ProductCreationOrigin::HistoricalInternal(_)) => {
            Err(DbError::ProductCreationIntentInvalid(
                "historical internal creation provenance cannot be used for a new request".into(),
            ))
        }
        _ => Err(DbError::CurrentCoordinatorRequired),
    }
}

fn normalize_product_creation_intent(intent: &ProductCreationIntent) -> DbResult<()> {
    if intent.cwd.trim().is_empty() {
        return Err(DbError::Serialization(
            "product creation cwd must not be empty".to_string(),
        ));
    }
    if intent.objective.trim().is_empty() && intent.images.is_empty() {
        return Err(DbError::Serialization(
            "product creation objective must not be empty unless images are provided".to_string(),
        ));
    }
    if intent
        .images
        .iter()
        .any(|image| image.media_type.trim().is_empty() || image.data.trim().is_empty())
    {
        return Err(DbError::Serialization(
            "product creation images require a media type and non-empty payload".to_string(),
        ));
    }
    Ok(())
}

fn next_product_creation_retry_at(attempt_count: i64, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    PRODUCT_CREATION_RETRY_DELAYS_SECONDS
        .get(usize::try_from(attempt_count.saturating_sub(1)).ok()?)
        .map(|seconds| now + chrono::Duration::seconds(*seconds))
}

fn parse_product_creation_resource_reservation_row(
    row: &SqliteRow,
) -> Result<ProductCreationResourceReservation, sqlx::Error> {
    Ok(ProductCreationResourceReservation {
        id: row.try_get("id")?,
        request_id: row.try_get("request_id")?,
        generation: row.try_get("generation")?,
        repository_identity: row.try_get("repository_identity")?,
        resource_identity: row.try_get("resource_identity")?,
        status: row.try_get("status")?,
        ownership_token: row.try_get("ownership_token")?,
    })
}

fn decode_stored_creation_images(
    row: &SqliteRow,
    images_json: &str,
) -> Result<StoredProductCreationImages, sqlx::Error> {
    #[derive(serde::Deserialize)]
    struct PayloadRow {
        ordinal: i64,
        media_type: String,
        data: String,
    }
    let payload: Vec<PayloadRow> =
        serde_json::from_str(images_json).map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
    let identity_json: String = row.try_get("image_identity_json")?;
    let identity: Vec<ImageReplayIdentity> = serde_json::from_str(&identity_json)
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
    let retired: bool = row.try_get("images_retired")?;
    if identity.len() > 20
        || identity.iter().enumerate().any(|(n, image)| {
            i64::try_from(n) != Ok(image.ordinal) || image.data_sha256.len() != 64
        })
    {
        return Err(sqlx::Error::Decode(
            "creation image identity has missing ordinal".into(),
        ));
    }
    if retired {
        if !payload.is_empty() {
            return Err(sqlx::Error::Decode(
                "retired creation retains image payload".into(),
            ));
        }
        return Ok(StoredProductCreationImages::Retired(identity));
    }
    if payload.len() != identity.len() {
        return Err(sqlx::Error::Decode(
            "live creation image payload incomplete".into(),
        ));
    }
    let mut images = Vec::with_capacity(payload.len());
    for (n, (image, fingerprint)) in payload.into_iter().zip(&identity).enumerate() {
        let ordinal = i64::try_from(n).map_err(|_| {
            sqlx::Error::Decode("creation image ordinal exceeds SQLite integer range".into())
        })?;
        if image.ordinal != ordinal || image.media_type != fingerprint.media_type {
            return Err(sqlx::Error::Decode(
                "creation image order or media type mismatch".into(),
            ));
        }
        let live = ProductCreationImage {
            media_type: image.media_type,
            data: image.data,
        };
        if ImageReplayIdentity::of(n, &live).data_sha256 != fingerprint.data_sha256 {
            return Err(sqlx::Error::Decode(
                "creation image payload digest mismatch".into(),
            ));
        }
        images.push(live);
    }
    Ok(StoredProductCreationImages::Live(images))
}

#[allow(clippy::needless_pass_by_value)]
fn parse_product_creation_job_row(row: SqliteRow) -> Result<ProductCreationJobRecord, sqlx::Error> {
    let request_id: String = row.try_get("request_id")?;
    let images_json: String = row.try_get("images_json")?;
    let images = decode_stored_creation_images(&row, &images_json)?;
    Ok(ProductCreationJobRecord {
        request_id,
        product_conversation_id: ProductConversationId::parse(
            &row.try_get::<String, _>("product_conversation_id")?,
        )
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
        intent: ProductCreationIntent {
            cwd: row.try_get("cwd")?,
            objective: row.try_get("objective")?,
            origin: ProductCreationOrigin::from_row(&row)?,
            model: row.try_get("model")?,
            access_plan: row.try_get("access_plan")?,
            workspace: workspace_from_row(&row)?,
            effort: row
                .try_get::<Option<String>, _>("effort")?
                .map(|value| {
                    ModelEffort::from_str(&value).map_err(|error| sqlx::Error::Decode(error.into()))
                })
                .transpose()?,
            llm_language: LlmLanguage::parse_or_default(&row.try_get::<String, _>("llm_language")?),
            images,
        },
        status: row.try_get("status")?,
        provisioning_stage: provisioning_stage_from_row(&row)?,
        stage_updated_at: unix_micros_to_datetime(row.try_get("stage_updated_at_unix_micros")?)?,
        accepted_at: unix_micros_to_datetime(row.try_get("accepted_at_unix_micros")?)?,
        updated_at: unix_micros_to_datetime(row.try_get("updated_at_unix_micros")?)?,
        attempt_count: row.try_get("attempt_count")?,
        claim_generation: row.try_get("claim_generation")?,
        claim_worker_id: row.try_get("claim_worker_id")?,
        claim_token: row.try_get("claim_token")?,
        claim_lease_until: row
            .try_get::<Option<i64>, _>("claim_lease_until_unix_micros")?
            .map(unix_micros_to_datetime)
            .transpose()?,
        retry_at: row
            .try_get::<Option<i64>, _>("retry_at_unix_micros")?
            .map(unix_micros_to_datetime)
            .transpose()?,
        delivery_attempt_count: row.try_get("delivery_attempt_count")?,
        delivery_retry_at: row
            .try_get::<Option<i64>, _>("delivery_retry_at_unix_micros")?
            .map(unix_micros_to_datetime)
            .transpose()?,
        pin_exact_checkout_oid: row.try_get("pin_exact_checkout_oid")?,
        pin_logical_base: row.try_get("pin_logical_base")?,
        pin_freshness: row.try_get("pin_freshness")?,
        staging_path: row.try_get("staging_path")?,
        staging_repo_root: row.try_get("staging_repo_root")?,
        staging_exact_oid: row.try_get("staging_exact_oid")?,
        published_product_id: row
            .try_get::<Option<String>, _>("published_product_id")?
            .map(ProductConversationId::parse)
            .transpose()
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
        published_conversation_id: row.try_get("published_conversation_id")?,
        last_error: row.try_get("last_error")?,
        cancelled_at: row
            .try_get::<Option<i64>, _>("cancelled_at_unix_micros")?
            .map(unix_micros_to_datetime)
            .transpose()?,
        deletion_requested_at: row
            .try_get::<Option<i64>, _>("deletion_requested_at_unix_micros")?
            .map(unix_micros_to_datetime)
            .transpose()?,
    })
}

#[cfg(feature = "test-support")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParentFirstTestPoint {
    BeforeDirectoryAdmission,
    AfterDirectoryAdmission,
    BeforeLinkAdmission,
    AfterLinkAdmission,
}

#[cfg(feature = "test-support")]
#[derive(Debug)]
pub(crate) struct ParentFirstTestPause {
    request_id: String,
    point: ParentFirstTestPoint,
    reached: tokio::sync::oneshot::Sender<()>,
    resume: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(feature = "test-support")]
impl Database {
    /// # Panics
    /// Panics if another parent-first qualification pause is already installed or its mutex is poisoned.
    pub fn qualification_pause_parent_first(
        &self,
        request_id: &str,
        point: ParentFirstTestPoint,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let previous = self
            .product_creation_test_now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .parent_first_pause
            .replace(ParentFirstTestPause {
                request_id: request_id.to_owned(),
                point,
                reached: reached_tx,
                resume: resume_rx,
            });
        assert!(previous.is_none());
        (reached_rx, resume_tx)
    }

    async fn qualification_reach_parent_first(
        &self,
        request_id: &str,
        point: ParentFirstTestPoint,
    ) {
        let pause = {
            let mut control = self
                .product_creation_test_now
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if control
                .parent_first_pause
                .as_ref()
                .is_some_and(|pause| pause.request_id == request_id && pause.point == point)
            {
                control.parent_first_pause.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.reached.send(());
            let _ = pause.resume.await;
        }
    }
}

impl Database {
    /// # Panics
    /// Panics if the test clock mutex is poisoned.
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_set_product_creation_now(&self, now: DateTime<Utc>) {
        self.product_creation_test_now.lock().unwrap().now = Some(now);
    }

    /// # Panics
    /// Panics if the test clock mutex is poisoned.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn test_product_creation_now(&self) -> Option<DateTime<Utc>> {
        self.product_creation_test_now.lock().unwrap().now
    }

    #[cfg(feature = "test-support")]
    pub fn qualification_enable_worker_project(&self, request_id: &str) {
        self.product_creation_test_now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .private_worker_request = Some(request_id.to_owned());
    }

    #[must_use]
    pub fn is_private_worker_project(&self, request_id: &str) -> bool {
        self.private_worker_project_request().as_deref() == Some(request_id)
    }

    #[cfg(feature = "test-support")]
    #[must_use]
    pub fn qualification_is_worker_project(&self, request_id: &str) -> bool {
        self.is_private_worker_project(request_id)
    }

    #[cfg_attr(not(any(test, feature = "test-support")), allow(clippy::unused_self))]
    fn private_worker_project_request(&self) -> Option<String> {
        #[cfg(any(test, feature = "test-support"))]
        return self
            .product_creation_test_now
            .lock()
            .unwrap()
            .private_worker_request
            .clone();
        #[cfg(not(any(test, feature = "test-support")))]
        None
    }

    #[cfg_attr(not(any(test, feature = "test-support")), allow(clippy::unused_self))]
    fn product_creation_fence_now(&self) -> i64 {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(now) = self.test_product_creation_now() {
            return now.timestamp_micros();
        }
        unix_micros_now()
    }

    pub async fn product_creation_objective_already_durably_accepted(
        &self,
        request_id: &str,
        steering_fingerprint: Option<&SteeringAcceptanceFingerprint>,
        intent: &ProductCreationIntent,
    ) -> DbResult<bool> {
        normalize_product_creation_intent(intent)?;
        let Some(record) = self.load_product_creation_job(request_id).await? else {
            return Ok(false);
        };
        let expected_fingerprint = format!("product-create:{request_id}");
        Ok(match steering_fingerprint {
            Some(SteeringAcceptanceFingerprint::LegacyUnknown) => false,
            Some(SteeringAcceptanceFingerprint::Exact(exact)) => {
                exact == &expected_fingerprint && record.intent == *intent
            }
            None => record.intent == *intent,
        })
    }

    pub async fn get_product_creation_job(
        &self,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationJobRecord>> {
        self.load_product_creation_job(request_id).await
    }

    async fn load_product_creation_job(
        &self,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationJobRecord>> {
        let mut connection = self.pool.acquire().await?;
        Self::get_product_creation_job_on(&mut connection, request_id).await
    }

    async fn get_product_creation_job_on(
        connection: &mut sqlx::SqliteConnection,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationJobRecord>> {
        sqlx::query(
            "SELECT j.request_id, j.product_conversation_id, j.cwd, j.objective, j.objective_origin, j.objective_slack_request_id, j.objective_source_instance_id, j.objective_source_product_conversation_id, j.objective_source_transcript_id, j.objective_source_message_id, j.objective_source_tool_use_id, j.model, j.effort, j.access_plan, j.workspace, j.llm_language, j.status,
                    j.provisioning_stage, j.stage_updated_at_unix_micros,
                    j.accepted_at_unix_micros, j.updated_at_unix_micros, j.attempt_count,
                    j.claim_generation, j.claim_worker_id, j.claim_token,
                    j.claim_lease_until_unix_micros, j.retry_at_unix_micros,
                    j.delivery_attempt_count, j.delivery_retry_at_unix_micros,
                    j.pin_exact_checkout_oid, j.pin_logical_base, j.pin_freshness,
                    j.staging_path, j.staging_repo_root, j.staging_exact_oid,
                    j.published_product_id, j.published_conversation_id, j.last_error,
                    j.cancelled_at_unix_micros, j.deletion_requested_at_unix_micros,
                    COALESCE((
                        SELECT json_group_array(json_object('ordinal', i.ordinal, 'media_type', i.media_type, 'data', i.data))
                        FROM (
                            SELECT ordinal, media_type, data
                            FROM product_creation_job_images
                            WHERE request_id = j.request_id
                            ORDER BY ordinal
                        ) i
                    ), '[]') AS images_json,
                    (SELECT COALESCE(json_group_array(json_object('ordinal', f.ordinal, 'media_type', f.media_type, 'data_sha256', f.data_sha256)), '[]') FROM
                        (SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = j.request_id ORDER BY ordinal) f) AS image_identity_json,
                    EXISTS(SELECT 1 FROM product_creation_retired_images WHERE request_id = j.request_id) AS images_retired
             FROM product_creation_jobs j
             WHERE j.request_id = ?1",
        )
        .bind(request_id)
        .try_map(parse_product_creation_job_row)
        .fetch_optional(connection)
        .await
        .map_err(DbError::Sqlx)
    }

    pub async fn immutable_starting_oid_for_conversation(
        &self,
        conversation_id: &str,
    ) -> DbResult<Option<String>> {
        sqlx::query_scalar(
            "SELECT COALESCE(provisioning.exact_checkout_oid, direct.staging_exact_oid)
             FROM conversations conversation
             LEFT JOIN conversation_creation_jobs provisioning
               ON provisioning.conversation_id = conversation.id
             LEFT JOIN product_creation_jobs direct
               ON direct.published_product_id = conversation.product_conversation_id
             WHERE conversation.id = ?1
             LIMIT 1",
        )
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(DbError::Sqlx)
    }

    pub async fn product_creation_project_options_as_federation(
        &self,
        authority: &FederationConversationAuthority,
        after_id: Option<&str>,
    ) -> DbResult<Vec<(String, String)>> {
        self.product_creation_project_options_authorized(
            ProjectOptionAuthority::Federation(authority),
            after_id,
        )
        .await
    }

    pub async fn product_creation_project_options_as_coordinator(
        &self,
        transcript_id: &str,
        after_id: Option<&str>,
    ) -> DbResult<Vec<(String, String)>> {
        self.product_creation_project_options_authorized(
            ProjectOptionAuthority::Coordinator(transcript_id),
            after_id,
        )
        .await
    }

    async fn product_creation_project_options_authorized(
        &self,
        authority: ProjectOptionAuthority<'_>,
        after_id: Option<&str>,
    ) -> DbResult<Vec<(String, String)>> {
        let mut tx = self.pool.begin().await?;
        match authority {
            ProjectOptionAuthority::Coordinator(transcript_id) => {
                crate::product_conversation_rename::require_current_gc_tx(&mut tx, transcript_id)
                    .await?;
            }
            ProjectOptionAuthority::Federation(peer) => peer.require_tx(&mut tx).await?,
        }
        let projects = sqlx::query_as::<_, (String, String)>(
            "SELECT id, canonical_path FROM projects WHERE (?1 IS NULL OR id > ?1) ORDER BY id LIMIT 64",
        )
        .bind(after_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(projects)
    }

    pub async fn get_product_creation_job_as_federation(
        &self,
        authority: &FederationConversationAuthority,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationJobRecord>> {
        let mut tx = self.pool.begin().await?;
        authority.require_tx(&mut tx).await?;
        let job = Self::get_product_creation_job_on(&mut tx, request_id).await?;
        if let Some(job) = &job {
            require_creation_read_owner(&job.intent.origin, authority)?;
        }
        tx.rollback().await?;
        Ok(job)
    }

    pub async fn read_product_creation_status_as_federation(
        &self,
        authority: &FederationConversationAuthority,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationStatusRead>> {
        self.read_product_creation_status_authorized(
            "",
            request_id,
            Some(authority),
            #[cfg(test)]
            None,
        )
        .await
    }

    pub async fn get_product_creation_job_as_coordinator(
        &self,
        transcript_id: &str,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationJobRecord>> {
        let mut tx = self.pool.begin().await?;
        crate::product_conversation_rename::require_current_gc_tx(&mut tx, transcript_id).await?;
        let job = Self::get_product_creation_job_on(&mut tx, request_id).await?;
        if job.as_ref().is_some_and(|job| {
            matches!(
                job.intent.origin,
                ProductCreationOrigin::FederatedConversation { .. }
            )
        }) {
            return Err(DbError::CurrentCoordinatorRequired);
        }
        tx.commit().await?;
        Ok(job)
    }

    /// Read native creation reconciliation evidence and current Coordinator authority together.
    /// # Errors
    /// Returns an error if persisted Coordinator authority or snapshot decoding fails.
    pub async fn read_product_creation_status_as_coordinator(
        &self,
        transcript_id: &str,
        request_id: &str,
    ) -> DbResult<Option<ProductCreationStatusRead>> {
        self.read_product_creation_status_as_coordinator_inner(
            transcript_id,
            request_id,
            #[cfg(test)]
            None,
        )
        .await
    }

    pub async fn read_public_product_creation_status(
        &self,
        request_id: &str,
    ) -> DbResult<Option<PublicProductCreationStatusRead>> {
        let mut tx = self.pool.begin().await?;
        let Some(job) = Self::get_product_creation_job_on(&mut tx, request_id).await? else {
            tx.rollback().await?;
            return Ok(None);
        };
        if creation_source_instance_id(&job.intent.origin).is_some() {
            tx.rollback().await?;
            return Ok(None);
        }
        let publication = Self::product_creation_publication_on(&mut tx, &job).await?;
        let has_supplied_preparation: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_supplied_preparations WHERE request_id = ?1)",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(Some(PublicProductCreationStatusRead {
            has_supplied_preparation,
            job,
            publication,
        }))
    }

    async fn product_creation_publication_on(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        job: &ProductCreationJobRecord,
    ) -> DbResult<Option<ProductCreationPublicationRead>> {
        let Some(conversation_id) = &job.published_conversation_id else {
            return Ok(None);
        };
        let transcript_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)")
                .bind(conversation_id)
                .fetch_one(&mut **tx)
                .await?;
        match (transcript_exists, job.status.as_str()) {
            (true, "published") => {
                match Self::get_ordinary_product_conversation_on(tx, &job.product_conversation_id)
                    .await
                {
                    Ok(aggregate) => Ok(Some(ProductCreationPublicationRead::Available {
                        conversation_id: conversation_id.clone(),
                        aggregate: Box::new(aggregate),
                    })),
                    Err(DbError::ConversationNotFound(_)) => {
                        Ok(Some(ProductCreationPublicationRead::Historical {
                            conversation_id: conversation_id.clone(),
                        }))
                    }
                    Err(error) => Err(error),
                }
            }
            (true, _) => Ok(None),
            (false, _) => Ok(Some(ProductCreationPublicationRead::Historical {
                conversation_id: conversation_id.clone(),
            })),
        }
    }

    async fn read_product_creation_status_as_coordinator_inner(
        &self,
        transcript_id: &str,
        request_id: &str,
        #[cfg(test)] after_job: Option<
            std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>,
        >,
    ) -> DbResult<Option<ProductCreationStatusRead>> {
        self.read_product_creation_status_authorized(
            transcript_id,
            request_id,
            None,
            #[cfg(test)]
            after_job,
        )
        .await
    }

    async fn read_product_creation_status_authorized(
        &self,
        transcript_id: &str,
        request_id: &str,
        authority: Option<&FederationConversationAuthority>,
        #[cfg(test)] after_job: Option<
            std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>,
        >,
    ) -> DbResult<Option<ProductCreationStatusRead>> {
        let mut tx = self.pool.begin().await?;
        if let Some(authority) = authority {
            authority.require_tx(&mut tx).await?;
        } else {
            crate::product_conversation_rename::require_current_gc_tx(&mut tx, transcript_id)
                .await?;
        }
        let Some(job) = Self::get_product_creation_job_on(&mut tx, request_id).await? else {
            tx.rollback().await?;
            return Ok(None);
        };
        if let Some(authority) = authority {
            require_creation_read_owner(&job.intent.origin, authority)?;
        } else if matches!(
            job.intent.origin,
            ProductCreationOrigin::FederatedConversation { .. }
        ) {
            return Err(DbError::CurrentCoordinatorRequired);
        }
        #[cfg(test)]
        if let Some(after_job) = after_job {
            after_job.await;
        }
        let initial_objective_execution =
            Self::product_creation_initial_execution_on(&mut tx, request_id).await?;
        let publication = Self::product_creation_publication_on(&mut tx, &job).await?;
        let status = ProductCreationStatusRead {
            request_id: job.request_id,
            product_conversation_id: job.product_conversation_id,
            status: job.status,
            provisioning_stage: job.provisioning_stage,
            stage_updated_at: job.stage_updated_at,
            retry_at: job.retry_at.or(job.delivery_retry_at),
            error: job.last_error,
            publication,
            initial_objective_execution,
        };
        tx.rollback().await?;
        Ok(Some(status))
    }

    #[allow(clippy::too_many_lines)] // One transaction reserves identity, source binding, and objective.
    pub async fn accept_product_creation(
        &self,
        request_id: &str,
        intent: &ProductCreationIntent,
    ) -> DbResult<ProductCreationAcceptOutcome> {
        normalize_product_creation_intent(intent)?;
        self.accept_product_creation_resolved(request_id, None, |_| Ok(intent.clone()))
            .await
    }

    /// Serializes caller authorization, durable winner selection, and new-intent validation.
    /// The resolver sees the existing accepted job before it is asked to prepare a candidate.
    #[allow(clippy::too_many_lines)]
    pub async fn accept_product_creation_resolved<F>(
        &self,
        request_id: &str,
        current_gc_transcript_id: Option<&str>,
        resolve: F,
    ) -> DbResult<ProductCreationAcceptOutcome>
    where
        F: FnMut(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        match self
            .accept_product_creation_resolved_classified(
                request_id,
                current_gc_transcript_id,
                resolve,
            )
            .await
        {
            crate::workflow::LocalAuthorityResult::DurableFactEstablished(result) => result,
            crate::workflow::LocalAuthorityResult::DurableFactUnclassified => Err(
                DbError::Serialization("product creation commit outcome is unclassified".into()),
            ),
        }
    }

    pub async fn accept_product_creation_resolved_classified<F>(
        &self,
        request_id: &str,
        current_gc_transcript_id: Option<&str>,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnMut(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        self.accept_product_creation_authorized(
            request_id,
            current_gc_transcript_id,
            None,
            resolve,
            ProductCreationCommit::Normal,
        )
        .await
    }

    pub async fn accept_product_creation_as_federation<F>(
        &self,
        authority: &FederationConversationAuthority,
        request_id: &str,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnMut(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        self.accept_product_creation_authorized(
            request_id,
            None,
            Some(authority),
            resolve,
            ProductCreationCommit::Normal,
        )
        .await
    }

    async fn insert_product_creation_job_on(
        connection: &mut sqlx::SqliteConnection,
        request_id: &str,
        conversation_id: &ProductConversationId,
        intent: &ProductCreationIntent,
        now: i64,
    ) -> DbResult<u64> {
        if matches!(&intent.origin, ProductCreationOrigin::HistoricalInternal(_)) {
            return Err(DbError::ProductCreationIntentInvalid(
                "historical internal creation provenance cannot be used for a new request".into(),
            ));
        }
        let inserted = crate::list_write::query(
            "INSERT OR IGNORE INTO product_creation_jobs (
                request_id, product_conversation_id, cwd, objective, objective_origin, objective_slack_request_id,
                objective_source_product_conversation_id, objective_source_transcript_id,
                objective_source_message_id, objective_source_tool_use_id, objective_source_instance_id,
                model, effort, llm_language, status,
                accepted_at_unix_micros, updated_at_unix_micros, stage_updated_at_unix_micros, access_plan, workspace
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?14, ?6, ?7, ?8, ?9, ?15, ?10, ?11, ?12, 'accepted', ?13, ?13, ?13, ?16, ?17)",
        )
        .bind(request_id)
        .bind(conversation_id.as_str())
        .bind(&intent.cwd)
        .bind(&intent.objective)
        .bind(intent.origin.as_str())
        .bind(match &intent.origin {
            ProductCreationOrigin::InternalConversation { product_conversation_id, .. } | ProductCreationOrigin::FederatedConversation { product_conversation_id, .. } => Some(product_conversation_id.as_str()),
            ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::HistoricalInternal(_)
            | ProductCreationOrigin::UserApi
            | ProductCreationOrigin::SlackGateway { .. } => None,
        })
        .bind(match &intent.origin {
            ProductCreationOrigin::InternalConversation { transcript_id, .. } | ProductCreationOrigin::FederatedConversation { transcript_id, .. } => Some(transcript_id.as_str()),
            ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::HistoricalInternal(_)
            | ProductCreationOrigin::UserApi
            | ProductCreationOrigin::SlackGateway { .. } => None,
        })
        .bind(match &intent.origin {
            ProductCreationOrigin::InternalConversation { source_call, .. } | ProductCreationOrigin::FederatedConversation { source_call, .. } => Some(source_call.message_id.as_str()),
            ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::HistoricalInternal(_)
            | ProductCreationOrigin::UserApi
            | ProductCreationOrigin::SlackGateway { .. } => None,
        })
        .bind(match &intent.origin {
            ProductCreationOrigin::InternalConversation { source_call, .. } | ProductCreationOrigin::FederatedConversation { source_call, .. } => Some(source_call.tool_use_id.as_str()),
            ProductCreationOrigin::UnknownHistorical
            | ProductCreationOrigin::HistoricalInternal(_)
            | ProductCreationOrigin::UserApi
            | ProductCreationOrigin::SlackGateway { .. } => None,
        })
        .bind(&intent.model)
        .bind(intent.effort.map(ModelEffort::as_wire_name))
        .bind(intent.llm_language.as_str())
        .bind(now)
        .bind(intent.origin.input_origin().slack_request_id())
        .bind(creation_source_instance_id(&intent.origin).map(|id| id.to_string()))
        .bind(&intent.access_plan)
        .bind(intent.workspace.as_str())
        .execute(&mut *connection)
        .await?
        .rows_affected();
        if inserted == 0 {
            return Ok(0);
        }
        if let ProductCreationOrigin::SlackGateway {
            request_id: source_id,
        } = &intent.origin
        {
            let changed = sqlx::query("UPDATE slack_gateway_bindings SET product_id=?2 WHERE creation_id=?1 AND binding_id=(SELECT binding_id FROM slack_gateway_requests WHERE request_id=?3) AND product_id IS NULL")
                .bind(request_id).bind(conversation_id.as_str()).bind(source_id).execute(&mut *connection).await?;
            if changed.rows_affected() != 1 {
                return Err(DbError::Serialization(
                    "Slack creation is not bound to its accepted source".into(),
                ));
            }
            sqlx::query("UPDATE slack_gateway_requests SET input_id=?2 WHERE request_id=?1 AND admission_state='accepted'").bind(source_id).bind(request_id).execute(&mut *connection).await?;
        }
        for (ordinal, image) in intent.images.iter().enumerate() {
            let ordinal_sql = i64::try_from(ordinal)
                .map_err(|_| DbError::Serialization("too many images".to_string()))?;
            sqlx::query(
                "INSERT INTO product_creation_job_images (request_id, ordinal, media_type, data)
                 VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(request_id)
            .bind(ordinal_sql)
            .bind(&image.media_type)
            .bind(&image.data)
            .execute(&mut *connection)
            .await?;
            sqlx::query("INSERT INTO product_creation_image_replay_identity (request_id, ordinal, media_type, data_sha256) VALUES (?1, ?2, ?3, ?4)")
                .bind(request_id).bind(ordinal_sql)
                .bind(&image.media_type).bind(ImageReplayIdentity::of(ordinal, image).data_sha256)
                .execute(&mut *connection).await?;
        }
        Ok(inserted)
    }

    /// Settle an ambiguous managed Project request under the same `SQLite` writer
    /// lock used by admission. The resolver must apply the normal replay rules.
    #[cfg(unix)]
    pub async fn settle_managed_project_request_classified<F>(
        &self,
        request_id: &str,
        project_id: &str,
        expected_roots: &[(String, String)],
        submitted: &PausedProjectIntent<'_>,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<PausedProjectSettlement>>
    where
        F: FnOnce(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        use crate::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        let fingerprint = paused_project_intent_fingerprint(project_id, expected_roots, submitted);
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return DurableFactEstablished(Err(error.into())),
        };
        let decision: DbResult<PausedProjectSettlement> = async {
            let receipt: Option<(String, Option<String>, Option<String>, String)> = sqlx::query_as(
                "SELECT outcome, successor_request_id, accepted_product_conversation_id, intent_fingerprint FROM project_paused_settlements WHERE request_id=?1",
            ).bind(request_id).fetch_optional(&mut *tx).await?;
            if let Some((outcome, successor, _, stored_fingerprint)) = &receipt {
                if stored_fingerprint != &fingerprint { return Ok(PausedProjectSettlement::Conflict); }
                if outcome == "successor" {
                    return Ok(PausedProjectSettlement::Successor(successor.clone().ok_or_else(|| DbError::Serialization("successor settlement omitted its request ID".to_string()))?));
                }
                if outcome != "accepted" { return Err(DbError::Serialization("invalid settlement outcome".to_string())); }
            }
            let job = Self::get_product_creation_job_on(&mut tx, request_id).await?;
            let deleted: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM deleted_managed_project_requests WHERE request_id=?1)")
                .bind(request_id).fetch_one(&mut *tx).await?;
            let reserved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_paused_settlements WHERE successor_request_id=?1)")
                .bind(request_id).fetch_one(&mut *tx).await?;
            if job.is_none() && deleted { return Ok(PausedProjectSettlement::Conflict); }
            if let Some(published) = job.as_ref().and_then(|job| job.published_product_id.as_ref()) {
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_conversations WHERE id=?1)")
                    .bind(published.as_str()).fetch_one(&mut *tx).await?;
                if !exists { return Ok(PausedProjectSettlement::Conflict); }
            }
            if reserved {
                sqlx::query("UPDATE project_paused_settlements SET successor_submission_fingerprint=COALESCE(successor_submission_fingerprint,?2) WHERE successor_request_id=?1")
                    .bind(request_id).bind(&fingerprint).execute(&mut *tx).await?;
                let saved: Option<String> = sqlx::query_scalar("SELECT successor_submission_fingerprint FROM project_paused_settlements WHERE successor_request_id=?1")
                    .bind(request_id).fetch_one(&mut *tx).await?;
                if saved.as_deref() != Some(fingerprint.as_str()) { return Ok(PausedProjectSettlement::Conflict); }
            }
            if let Some((_, _, accepted, _)) = &receipt {
                let product = accepted.as_ref().ok_or_else(|| DbError::Serialization("accepted settlement omitted its product ID".to_string()))?;
                return if job.as_ref().is_some_and(|job| job.product_conversation_id.as_str() == product) {
                    Ok(PausedProjectSettlement::Accepted(product.clone()))
                } else { Ok(PausedProjectSettlement::Conflict) };
            }
            let mut matched = None;
            let job_exists = job.is_some();
            if let Some(job) = job {
                let owner: Option<(String, String)> = sqlx::query_as(
                    "SELECT p.project_id, p.git_policy FROM product_creation_projects p JOIN managed_project_members m ON m.request_id=p.request_id WHERE p.request_id=?1",
                ).bind(request_id).fetch_optional(&mut *tx).await?;
                let roots: Vec<(String, String)> = sqlx::query_as(
                    "SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal",
                ).bind(request_id).fetch_all(&mut *tx).await?;
                let intent = resolve(ProductCreationResolution::Existing(&job))?;
                let policy = match intent.workspace {
                    ProductCreationWorkspace::ManagedWorktree => "managed",
                    ProductCreationWorkspace::UseThisCheckout => "direct",
                };
                if roots == expected_roots && owner.as_ref().is_some_and(|(owner, saved_policy)| owner == project_id && saved_policy == policy)
                    && matches!(&job.intent.origin, ProductCreationOrigin::UserApi)
                    && job.intent.matches_retry(&intent) {
                    matched = Some(job.product_conversation_id.to_string());
                }
            }
            if job_exists && matched.is_none() {
                return Ok(PausedProjectSettlement::Conflict);
            }
            if let Some(accepted) = matched {
                sqlx::query("INSERT INTO project_paused_settlements(request_id,outcome,accepted_product_conversation_id,intent_fingerprint) VALUES (?1,'accepted',?2,?3)")
                    .bind(request_id).bind(&accepted).bind(&fingerprint).execute(&mut *tx).await?;
                Ok(PausedProjectSettlement::Accepted(accepted))
            } else {
                let successor = loop {
                    let candidate = uuid::Uuid::new_v4().to_string();
                    let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id=?1 UNION ALL SELECT 1 FROM project_paused_settlements WHERE request_id=?1 OR successor_request_id=?1 UNION ALL SELECT 1 FROM deleted_managed_project_requests WHERE request_id=?1)")
                        .bind(&candidate).fetch_one(&mut *tx).await?;
                    if candidate != request_id && !occupied { break candidate; }
                };
                sqlx::query("INSERT INTO project_paused_settlements(request_id,outcome,successor_request_id,intent_fingerprint) VALUES (?1,'successor',?2,?3)")
                    .bind(request_id).bind(&successor).bind(&fingerprint).execute(&mut *tx).await?;
                Ok(PausedProjectSettlement::Successor(successor))
            }
        }.await;
        match decision {
            Ok(outcome) => match tx.commit().await {
                Ok(()) => DurableFactEstablished(Ok(outcome)),
                Err(_) => DurableFactUnclassified,
            },
            Err(error) => match tx.rollback().await {
                Ok(()) => DurableFactEstablished(Err(error)),
                Err(_) => DurableFactUnclassified,
            },
        }
    }

    pub async fn bind_project_successor_submission_classified(
        &self,
        request_id: &str,
        project_id: &str,
        expected_roots: &[(String, String)],
        submitted: &PausedProjectIntent<'_>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProjectSubmissionBinding>> {
        use crate::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        let fingerprint = paused_project_intent_fingerprint(project_id, expected_roots, submitted);
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return DurableFactEstablished(Err(error.into())),
        };
        let decision: DbResult<ProjectSubmissionBinding> = async {
            let bound: Option<Option<String>> = sqlx::query_scalar("SELECT successor_submission_fingerprint FROM project_paused_settlements WHERE successor_request_id=?1")
                .bind(request_id).fetch_optional(&mut *tx).await?;
            if bound.as_ref().and_then(Option::as_ref).is_some_and(|saved| saved != &fingerprint) { return Ok(ProjectSubmissionBinding::Conflict); }
            let receipt: Option<(String, String)> = sqlx::query_as("SELECT outcome,intent_fingerprint FROM project_paused_settlements WHERE request_id=?1")
                .bind(request_id).fetch_optional(&mut *tx).await?;
            if let Some((outcome, saved)) = receipt {
                if outcome == "successor" { return Ok(if saved == fingerprint { ProjectSubmissionBinding::Settled } else { ProjectSubmissionBinding::Conflict }); }
                return Ok(if Self::get_product_creation_job_on(&mut tx, request_id).await?.is_some() { ProjectSubmissionBinding::Proceed } else { ProjectSubmissionBinding::Conflict });
            }
            let deleted: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM deleted_managed_project_requests WHERE request_id=?1)")
                .bind(request_id).fetch_one(&mut *tx).await?;
            if deleted { return Ok(ProjectSubmissionBinding::Conflict); }
            if bound.is_none() { return Ok(ProjectSubmissionBinding::Proceed); }
            if bound == Some(None) {
                sqlx::query("UPDATE project_paused_settlements SET successor_submission_fingerprint=?2 WHERE successor_request_id=?1 AND successor_submission_fingerprint IS NULL")
                    .bind(request_id).bind(&fingerprint).execute(&mut *tx).await?;
            }
            Ok(ProjectSubmissionBinding::Proceed)
        }.await;
        match decision {
            Ok(outcome) => match tx.commit().await {
                Ok(()) => DurableFactEstablished(Ok(outcome)),
                Err(_) => DurableFactUnclassified,
            },
            Err(error) => match tx.rollback().await {
                Ok(()) => DurableFactEstablished(Err(error)),
                Err(_) => DurableFactUnclassified,
            },
        }
    }

    /// Accepts an inert Project request and its observed roots in one write transaction.
    /// A replay uses the original capture and never re-observes the blueprint.
    ///
    /// # Errors
    /// Returns an error if the Project is inactive, changed, or persistence fails.
    pub async fn accept_project_member(
        &self,
        request_id: &str,
        project_id: &str,
        intent: &ProductCreationIntent,
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
    ) -> DbResult<ProductCreationAcceptOutcome> {
        self.accept_project_member_inner(request_id, project_id, intent, capture, false)
            .await
    }

    #[cfg(any(
        all(target_os = "linux", feature = "test-support"),
        all(target_os = "macos", any(test, feature = "test-support"))
    ))]
    pub async fn accept_unowned_project_for_qualification(
        &self,
        request_id: &str,
        project_id: &str,
        intent: &ProductCreationIntent,
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
    ) -> DbResult<ProductCreationAcceptOutcome> {
        if intent.workspace != ProductCreationWorkspace::UseThisCheckout {
            return Err(DbError::ProductCreationIntentInvalid(
                "direct checkout required".into(),
            ));
        }
        self.accept_project_member_inner(request_id, project_id, intent, capture, true)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn accept_project_member_inner(
        &self,
        request_id: &str,
        project_id: &str,
        intent: &ProductCreationIntent,
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
        direct: bool,
    ) -> DbResult<ProductCreationAcceptOutcome> {
        let (mut tx, custody) = input_custody::reservation_preflight(&self.pool, |reservations| {
            input_custody::project_input_conflict(reservations, request_id, capture)
        })
        .await?;
        if let Some(job) = Self::get_product_creation_job_on(&mut tx, request_id).await? {
            let owner: Option<(String, String)> = sqlx::query_as(
                "SELECT project_id, git_policy FROM product_creation_projects WHERE request_id = ?1 AND NOT EXISTS (SELECT 1 FROM managed_project_members WHERE request_id = ?1)",
            )
            .bind(request_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            return Ok(
                if (direct || intent.workspace == ProductCreationWorkspace::ManagedWorktree)
                    && owner.as_ref().is_some_and(|(owner, policy)| {
                        owner == project_id && policy == if direct { "direct" } else { "managed" }
                    })
                    && matches!(&job.intent.origin, ProductCreationOrigin::UserApi)
                    && job.intent.matches_retry(intent)
                {
                    ProductCreationAcceptOutcome::Replayed(job)
                } else {
                    ProductCreationAcceptOutcome::Conflict
                },
            );
        }
        let fenced: bool = sqlx::query_scalar(PROJECT_CREATION_ID_FENCED_SQL)
            .bind(request_id)
            .fetch_one(&mut *tx)
            .await?;
        if fenced {
            tx.rollback().await?;
            return Ok(ProductCreationAcceptOutcome::Conflict);
        }

        if custody.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "Project input is reserved for unpublished creation".into(),
            ));
        }
        normalize_product_creation_intent(intent)?;
        if !direct && intent.workspace != ProductCreationWorkspace::ManagedWorktree {
            return Err(DbError::ProductCreationIntentInvalid(
                "Project direct checkout composition is not supported".into(),
            ));
        }
        let roots = capture
            .ok_or_else(|| DbError::Serialization("validated Project capture required".into()))?
            .roots();
        if !matches!(&intent.origin, ProductCreationOrigin::UserApi) || roots.is_empty() {
            return Err(DbError::Serialization(
                "invalid Project creation intent".into(),
            ));
        }
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM named_projects WHERE id = ?1 AND archived = 0)",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
        let saved: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
        )
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
        if !active
            || saved.len() != roots.len()
            || !saved.iter().zip(roots).all(
                |((kind, location), (observed_kind, observed_location, resolved, _, _))| {
                    kind == observed_kind && location == observed_location && !resolved.is_empty()
                },
            )
        {
            return Err(DbError::Serialization(
                "Project missing, archived, or changed during validation".into(),
            ));
        }
        let product_id = ProductConversationId::new();
        let inserted = Self::insert_product_creation_job_on(
            &mut tx,
            request_id,
            &product_id,
            intent,
            unix_micros_now(),
        )
        .await?;
        if inserted != 1 {
            return Err(DbError::Serialization(
                "Project request identity conflict".into(),
            ));
        }
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES (?1, ?2, ?3, ?4)")
            .bind(request_id).bind(project_id).bind(if direct { "direct" } else { "managed" })
            .bind(i64::try_from(roots.len()).map_err(|_| DbError::Serialization("too many roots".into()))?)
            .execute(&mut *tx).await?;
        for (ordinal, (kind, location, resolved, identity, directory_identity)) in
            roots.iter().enumerate()
        {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| DbError::Serialization("too many roots".into()))?;
            sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")
                .bind(request_id).bind(ordinal).bind(kind).bind(location).bind(resolved)
                .bind(identity.as_ref().map(|i| &i.checkout)).bind(identity.as_ref().map(|i| &i.git_dir))
                .bind(identity.as_ref().map(|i| &i.common_dir)).bind(directory_identity).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let job = self
            .load_product_creation_job(request_id)
            .await?
            .ok_or_else(|| DbError::Serialization("accepted Project job missing".into()))?;
        Ok(ProductCreationAcceptOutcome::Accepted(job))
    }

    #[cfg(unix)]
    pub async fn accept_private_direct_project_classified<F>(
        &self,
        request_id: &str,
        project_id: &str,
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnOnce(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        use crate::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        let (mut tx, custody) =
            match input_custody::reservation_preflight(&self.pool, |reservations| {
                input_custody::project_input_conflict(reservations, request_id, capture)
            })
            .await
            {
                Ok(result) => result,
                Err(error) => return DurableFactEstablished(Err(error)),
            };
        let decision: DbResult<Option<ProductCreationAcceptOutcome>> = async {
            if let Some(job) = Self::get_product_creation_job_on(&mut tx, request_id).await? {
                let owner: Option<(String, String)> = sqlx::query_as(
                    "SELECT project_id, git_policy FROM product_creation_projects WHERE request_id = ?1 AND NOT EXISTS (SELECT 1 FROM managed_project_members WHERE request_id = ?1)",
                ).bind(request_id).fetch_optional(&mut *tx).await?;
                let intent = resolve(ProductCreationResolution::Existing(&job))?;
                return Ok(Some(if owner.as_ref().is_some_and(|(owner, policy)| owner == project_id && policy == "direct")
                    && matches!(&job.intent.origin, ProductCreationOrigin::UserApi)
                    && job.intent.matches_retry(&intent)
                { ProductCreationAcceptOutcome::Replayed(job) } else { ProductCreationAcceptOutcome::Conflict }));
            }
            let fenced: bool = sqlx::query_scalar(PROJECT_CREATION_ID_FENCED_SQL)
                .bind(request_id).fetch_one(&mut *tx).await?;
            if fenced { return Ok(Some(ProductCreationAcceptOutcome::Conflict)); }

            if custody.map_err(DbError::Serialization)? {
                return Err(DbError::Serialization("Project input is reserved for unpublished creation".into()));
            }
            let language: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'default_llm_language'")
                .fetch_optional(&mut *tx).await?;
            let intent = resolve(ProductCreationResolution::New {
                default_llm_language: language.as_deref().map(LlmLanguage::parse_or_default).unwrap_or_default(),
            })?;
            normalize_product_creation_intent(&intent)?;
            if intent.workspace != ProductCreationWorkspace::UseThisCheckout || !matches!(intent.origin, ProductCreationOrigin::UserApi) {
                return Err(DbError::ProductCreationIntentInvalid("private direct checkout required".into()));
            }
            let roots = capture.ok_or_else(|| DbError::Serialization("validated Project capture required".into()))?.roots();
            let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM named_projects WHERE id = ?1 AND archived = 0)")
                .bind(project_id).fetch_one(&mut *tx).await?;
            let saved: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal")
                .bind(project_id).fetch_all(&mut *tx).await?;
            if roots.len() != 2 || roots[0].0 != "git_checkout" || roots[1].0 != "directory" {
                return Err(DbError::ProductCreationIntentInvalid("private direct roots must be checkout then directory".into()));
            }
            if !active || saved.len() != roots.len() || !saved.iter().zip(roots).all(|((kind, location), (observed, path, resolved, _, _))| kind == observed && location == path && !resolved.is_empty()) {
                return Err(DbError::Serialization("Project missing, archived, or changed during validation".into()));
            }
            let product_id = ProductConversationId::new();
            if Self::insert_product_creation_job_on(&mut tx, request_id, &product_id, &intent, unix_micros_now()).await? != 1 {
                return Err(DbError::Serialization("Project request identity conflict".into()));
            }
            sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES (?1, ?2, 'direct', ?3)")
                .bind(request_id).bind(project_id)
                .bind(i64::try_from(roots.len()).map_err(|_| DbError::Serialization("too many roots".into()))?)
                .execute(&mut *tx).await?;
            for (ordinal, (kind, location, resolved, identity, directory_identity)) in roots.iter().enumerate() {
                let ordinal = i64::try_from(ordinal).map_err(|_| DbError::Serialization("too many roots".into()))?;
                sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")
                    .bind(request_id).bind(ordinal).bind(kind).bind(location).bind(resolved)
                    .bind(identity.as_ref().map(|i| &i.checkout)).bind(identity.as_ref().map(|i| &i.git_dir))
                    .bind(identity.as_ref().map(|i| &i.common_dir)).bind(directory_identity).execute(&mut *tx).await?;
            }
            Ok(None)
        }.await;
        match decision {
            Ok(None) => {
                if tx.commit().await.is_err() {
                    return DurableFactUnclassified;
                }
                DurableFactEstablished(
                    self.get_product_creation_job(request_id)
                        .await
                        .and_then(|job| {
                            job.ok_or_else(|| {
                                DbError::Serialization("accepted Project job missing".into())
                            })
                        })
                        .map(ProductCreationAcceptOutcome::Accepted),
                )
            }
            other => {
                if tx.rollback().await.is_err() {
                    return DurableFactUnclassified;
                }
                DurableFactEstablished(other.and_then(|outcome| {
                    outcome.ok_or_else(|| {
                        DbError::Serialization("accepted Project branch missing".into())
                    })
                }))
            }
        }
    }

    #[cfg(unix)]
    pub async fn accept_managed_project_member_classified<F>(
        &self,
        request_id: &str,
        project_id: &str,
        expected_roots: &[(String, String)],
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnOnce(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        self.accept_managed_project_member_with_submission_classified(
            request_id,
            project_id,
            expected_roots,
            capture,
            None,
            resolve,
        )
        .await
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    pub async fn accept_managed_project_member_with_submission_classified<F>(
        &self,
        request_id: &str,
        project_id: &str,
        expected_roots: &[(String, String)],
        capture: Option<&crate::project_root_observation::ValidatedProjectCapture>,
        submitted: Option<&PausedProjectIntent<'_>>,
        resolve: F,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnOnce(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        use crate::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        let (mut tx, custody) =
            match input_custody::reservation_preflight(&self.pool, |reservations| {
                input_custody::project_input_conflict(reservations, request_id, capture)
            })
            .await
            {
                Ok(result) => result,
                Err(error) => return DurableFactEstablished(Err(error)),
            };
        let decision: DbResult<Option<ProductCreationAcceptOutcome>> = async {
            let reserved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_paused_settlements WHERE successor_request_id=?1)")
                .bind(request_id).fetch_one(&mut *tx).await?;
            if reserved {
                let saved: Option<String> = sqlx::query_scalar("SELECT successor_submission_fingerprint FROM project_paused_settlements WHERE successor_request_id=?1")
                    .bind(request_id).fetch_one(&mut *tx).await?;
                let supplied = submitted.map(|value| paused_project_intent_fingerprint(project_id, expected_roots, value));
                if saved.is_none() || saved != supplied { return Ok(Some(ProductCreationAcceptOutcome::Conflict)); }
            }
            if let Some(job) = Self::get_product_creation_job_on(&mut tx, request_id).await? {
                let owner: Option<(String, String)> = sqlx::query_as(
                    "SELECT p.project_id, p.git_policy FROM product_creation_projects p JOIN managed_project_members m ON m.request_id = p.request_id WHERE p.request_id = ?1",
                ).bind(request_id).fetch_optional(&mut *tx).await?;
                let captured: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id = ?1 ORDER BY ordinal").bind(request_id).fetch_all(&mut *tx).await?;
                let intent = resolve(ProductCreationResolution::Existing(&job))?;
                return Ok(Some(if captured == expected_roots && owner.as_ref().is_some_and(|(owner, policy)| owner == project_id && policy == match intent.workspace { ProductCreationWorkspace::ManagedWorktree => "managed", ProductCreationWorkspace::UseThisCheckout => "direct" })
                    && matches!(&job.intent.origin, ProductCreationOrigin::UserApi)
                    && job.intent.matches_retry(&intent)
                { ProductCreationAcceptOutcome::Replayed(job) } else { ProductCreationAcceptOutcome::Conflict }));
            }
            let fenced: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_paused_settlements WHERE request_id=?1 AND successor_request_id IS NOT NULL) OR EXISTS(SELECT 1 FROM deleted_managed_project_requests WHERE request_id=?1)")
                .bind(request_id).fetch_one(&mut *tx).await?;
            if fenced { return Ok(Some(ProductCreationAcceptOutcome::Conflict)); }

            if custody.map_err(DbError::Serialization)? {
                return Err(DbError::Serialization("Project input is reserved for unpublished creation".into()));
            }
            let language: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'default_llm_language'")
                .fetch_optional(&mut *tx).await?;
            let intent = resolve(ProductCreationResolution::New {
                default_llm_language: language.as_deref().map(LlmLanguage::parse_or_default).unwrap_or_default(),
            })?;
            normalize_product_creation_intent(&intent)?;
            if !matches!(intent.origin, ProductCreationOrigin::UserApi) {
                return Err(DbError::ProductCreationIntentInvalid("user Project creation required".into()));
            }
            let roots = capture.ok_or_else(|| DbError::Serialization("validated Project capture required".into()))?.roots();
            let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM named_projects WHERE id = ?1 AND archived = 0)")
                .bind(project_id).fetch_one(&mut *tx).await?;
            let saved: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal")
                .bind(project_id).fetch_all(&mut *tx).await?;
            let supported_shape = matches!(roots, [first] if first.0 == "git_checkout")
                || matches!(roots, [first, second, shared] if first.0 == "git_checkout" && second.0 == "git_checkout" && shared.0 == "directory");
            if !supported_shape {
                return Err(DbError::ProductCreationIntentInvalid("managed roots must be one checkout, or two checkouts then a directory".into()));
            }
            if !active || saved != expected_roots || saved.len() != roots.len() || !saved.iter().zip(roots).all(|((kind, location), (observed, path, resolved, _, _))| kind == observed && location == path && !resolved.is_empty()) {
                return Err(DbError::ManagedProjectRecipeChanged);
            }
            validate_project_checkout_names(capture.ok_or_else(|| DbError::Serialization("validated Project capture required".into()))?)?;
            #[cfg(target_os = "macos")]
            self.prepare_mac_managed_project_parent(capture.ok_or_else(|| DbError::Serialization("validated Project capture required".into()))?)?;
            let product_id = ProductConversationId::new();
            if Self::insert_product_creation_job_on(&mut tx, request_id, &product_id, &intent, unix_micros_now()).await? != 1 {
                return Err(DbError::Serialization("Project request identity conflict".into()));
            }
            sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES (?1, ?2, ?3, ?4)")
                .bind(request_id).bind(project_id)
                .bind(match intent.workspace { ProductCreationWorkspace::ManagedWorktree => "managed", ProductCreationWorkspace::UseThisCheckout => "direct" })
                .bind(i64::try_from(roots.len()).map_err(|_| DbError::Serialization("too many roots".into()))?)
                .execute(&mut *tx).await?;
            sqlx::query("INSERT INTO managed_project_members (request_id) VALUES (?1)").bind(request_id).execute(&mut *tx).await?;
            for (ordinal, (kind, location, resolved, identity, directory_identity)) in roots.iter().enumerate() {
                let ordinal = i64::try_from(ordinal).map_err(|_| DbError::Serialization("too many roots".into()))?;
                sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")
                    .bind(request_id).bind(ordinal).bind(kind).bind(location).bind(resolved)
                    .bind(identity.as_ref().map(|i| &i.checkout)).bind(identity.as_ref().map(|i| &i.git_dir))
                    .bind(identity.as_ref().map(|i| &i.common_dir)).bind(directory_identity).execute(&mut *tx).await?;
            }
            Ok(None)
        }.await;
        match decision {
            Ok(None) => {
                if tx.commit().await.is_err() {
                    return DurableFactUnclassified;
                }
                DurableFactEstablished(
                    self.get_product_creation_job(request_id)
                        .await
                        .and_then(|job| {
                            job.ok_or_else(|| {
                                DbError::Serialization("accepted Project job missing".into())
                            })
                        })
                        .map(ProductCreationAcceptOutcome::Accepted),
                )
            }
            other => {
                if tx.rollback().await.is_err() {
                    return DurableFactUnclassified;
                }
                DurableFactEstablished(other.and_then(|outcome| {
                    outcome.ok_or_else(|| {
                        DbError::Serialization("accepted Project branch missing".into())
                    })
                }))
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn accept_product_creation_authorized<F>(
        &self,
        request_id: &str,
        current_gc_transcript_id: Option<&str>,
        authority: Option<&FederationConversationAuthority>,
        mut resolve: F,
        commit: ProductCreationCommit,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ProductCreationAcceptOutcome>>
    where
        F: FnMut(ProductCreationResolution<'_>) -> DbResult<ProductCreationIntent>,
    {
        use crate::workflow::LocalAuthorityResult;
        macro_rules! established_try {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(error) => {
                        return LocalAuthorityResult::DurableFactEstablished(Err(error.into()))
                    }
                }
            };
        }
        macro_rules! rollback_try {
            ($transaction:ident, $result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(error) => {
                        return match $transaction.rollback().await {
                            Ok(()) => {
                                LocalAuthorityResult::DurableFactEstablished(Err(error.into()))
                            }
                            Err(_) => LocalAuthorityResult::DurableFactUnclassified,
                        }
                    }
                }
            };
        }

        let local_instance_id = established_try!(self.instance_id().await);
        let accepted_product_conversation_id = ProductConversationId::new();
        let now = unix_micros_now();
        let mut tx = established_try!(self.pool.begin_with("BEGIN IMMEDIATE").await);
        if let Some(transcript_id) = current_gc_transcript_id {
            rollback_try!(
                tx,
                super::product_conversation_rename::require_current_gc_tx(&mut tx, transcript_id)
                    .await
            );
        }
        if let Some(authority) = authority {
            rollback_try!(tx, authority.require_tx(&mut tx).await);
        }
        let existing = rollback_try!(
            tx,
            Self::get_product_creation_job_on(&mut tx, request_id).await
        );
        if let Some(existing) = existing {
            let is_project: bool = rollback_try!(
                tx,
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id = ?1)"
                )
                .bind(request_id)
                .fetch_one(&mut *tx)
                .await
            );
            if is_project {
                if tx.rollback().await.is_err() {
                    return LocalAuthorityResult::DurableFactUnclassified;
                }
                return LocalAuthorityResult::DurableFactEstablished(Ok(
                    ProductCreationAcceptOutcome::Conflict,
                ));
            }
            rollback_try!(
                tx,
                require_creation_retry_owner(
                    &existing.intent.origin,
                    local_instance_id,
                    current_gc_transcript_id,
                    authority,
                )
            );
            let candidate =
                rollback_try!(tx, resolve(ProductCreationResolution::Existing(&existing)));
            if tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            return LocalAuthorityResult::DurableFactEstablished(Ok(
                if existing.intent.matches_retry(&candidate) {
                    ProductCreationAcceptOutcome::Replayed(existing)
                } else {
                    ProductCreationAcceptOutcome::Conflict
                },
            ));
        }
        let fenced: bool = rollback_try!(
            tx,
            sqlx::query_scalar(PROJECT_CREATION_ID_FENCED_SQL)
                .bind(request_id)
                .fetch_one(&mut *tx)
                .await
        );
        if fenced {
            if tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            return LocalAuthorityResult::DurableFactEstablished(Ok(
                ProductCreationAcceptOutcome::Conflict,
            ));
        }
        let language: Option<String> = rollback_try!(
            tx,
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'default_llm_language'")
                .fetch_optional(&mut *tx)
                .await
        );
        if tx.rollback().await.is_err() {
            return LocalAuthorityResult::DurableFactUnclassified;
        }
        let intent = established_try!(resolve(ProductCreationResolution::New {
            default_llm_language: language
                .as_deref()
                .map(LlmLanguage::parse_or_default)
                .unwrap_or_default(),
        }));
        established_try!(normalize_product_creation_intent(&intent));
        let input = std::path::Path::new(&intent.cwd);
        let (mut tx, custody) = established_try!(
            input_custody::reservation_preflight(&self.pool, |reservations| {
                if intent.workspace == ProductCreationWorkspace::UseThisCheckout {
                    let canonical = std::fs::canonicalize(input)
                        .map_err(|error| format!("checkout is unavailable: {error}"))?;
                    #[cfg(unix)]
                    crate::project_root_observation::checkout_identity(&canonical)?;
                    #[cfg(not(unix))]
                    if !canonical.is_dir() {
                        return Err("checkout is not a directory".into());
                    }
                }
                reservations.conflicts(request_id, &[input])
            })
            .await
        );
        if let Some(transcript_id) = current_gc_transcript_id {
            rollback_try!(
                tx,
                super::product_conversation_rename::require_current_gc_tx(&mut tx, transcript_id)
                    .await
            );
        }
        if let Some(authority) = authority {
            rollback_try!(tx, authority.require_tx(&mut tx).await);
        }
        rollback_try!(
            tx,
            require_creation_origin_tx(
                &mut tx,
                local_instance_id,
                current_gc_transcript_id,
                authority,
                &intent.origin
            )
            .await
        );
        let current_language: Option<String> = rollback_try!(
            tx,
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'default_llm_language'")
                .fetch_optional(&mut *tx)
                .await
        );
        let winner = rollback_try!(
            tx,
            Self::get_product_creation_job_on(&mut tx, request_id).await
        );
        if let Some(existing) = winner {
            let is_project: bool = rollback_try!(
                tx,
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id = ?1)"
                )
                .bind(request_id)
                .fetch_one(&mut *tx)
                .await
            );
            if is_project {
                if tx.rollback().await.is_err() {
                    return LocalAuthorityResult::DurableFactUnclassified;
                }
                return LocalAuthorityResult::DurableFactEstablished(Ok(
                    ProductCreationAcceptOutcome::Conflict,
                ));
            }
            rollback_try!(
                tx,
                require_creation_retry_owner(
                    &existing.intent.origin,
                    local_instance_id,
                    current_gc_transcript_id,
                    authority,
                )
            );
            let candidate =
                rollback_try!(tx, resolve(ProductCreationResolution::Existing(&existing)));
            if tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            return LocalAuthorityResult::DurableFactEstablished(Ok(
                if existing.intent.matches_retry(&candidate) {
                    ProductCreationAcceptOutcome::Replayed(existing)
                } else {
                    ProductCreationAcceptOutcome::Conflict
                },
            ));
        }
        let fenced: bool = rollback_try!(
            tx,
            sqlx::query_scalar(PROJECT_CREATION_ID_FENCED_SQL)
                .bind(request_id)
                .fetch_one(&mut *tx)
                .await
        );
        if fenced {
            if tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            return LocalAuthorityResult::DurableFactEstablished(Ok(
                ProductCreationAcceptOutcome::Conflict,
            ));
        }
        if current_language != language {
            rollback_try!(
                tx,
                Err::<(), _>(DbError::Serialization(
                    "creation preflight changed; retry request".into()
                ))
            );
        }
        let conflict = rollback_try!(tx, custody.map_err(DbError::Serialization));
        if conflict {
            rollback_try!(
                tx,
                Err::<(), _>(DbError::Serialization(
                    "creation input is unavailable or reserved for unpublished creation".into()
                ))
            );
        }
        let inserted = rollback_try!(
            tx,
            Self::insert_product_creation_job_on(
                &mut tx,
                request_id,
                &accepted_product_conversation_id,
                &intent,
                now,
            )
            .await
        );
        if inserted == 0 {
            if tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            let mut race_tx = established_try!(self.pool.begin_with("BEGIN IMMEDIATE").await);
            if let Some(transcript_id) = current_gc_transcript_id {
                rollback_try!(
                    race_tx,
                    super::product_conversation_rename::require_current_gc_tx(
                        &mut race_tx,
                        transcript_id,
                    )
                    .await
                );
            }
            if let Some(authority) = authority {
                rollback_try!(race_tx, authority.require_tx(&mut race_tx).await);
            }
            let existing = rollback_try!(
                race_tx,
                Self::get_product_creation_job_on(&mut race_tx, request_id).await
            )
            .ok_or_else(|| {
                DbError::Serialization("raced product creation disappeared".to_string())
            });
            let existing = rollback_try!(race_tx, existing);
            rollback_try!(
                race_tx,
                require_creation_retry_owner(
                    &existing.intent.origin,
                    local_instance_id,
                    current_gc_transcript_id,
                    authority,
                )
            );
            let candidate = rollback_try!(
                race_tx,
                resolve(ProductCreationResolution::Existing(&existing))
            );
            if race_tx.rollback().await.is_err() {
                return LocalAuthorityResult::DurableFactUnclassified;
            }
            return LocalAuthorityResult::DurableFactEstablished(Ok(
                if existing.intent.matches_retry(&candidate) {
                    ProductCreationAcceptOutcome::Replayed(existing)
                } else {
                    ProductCreationAcceptOutcome::Conflict
                },
            ));
        }
        if commit.execute(tx).await.is_err() {
            return LocalAuthorityResult::DurableFactUnclassified;
        }
        let record = match self.load_product_creation_job(request_id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                return LocalAuthorityResult::DurableFactEstablished(Err(DbError::Serialization(
                    "accepted product creation job missing".to_string(),
                )));
            }
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        LocalAuthorityResult::DurableFactEstablished(Ok(ProductCreationAcceptOutcome::Accepted(
            record,
        )))
    }

    pub async fn claim_product_creation(
        &self,
        request_id: &str,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        self.claim_product_creation_kind(request_id, worker_id, token, now, lease_duration, false)
            .await
    }

    pub async fn claim_project_product_creation(
        &self,
        request_id: &str,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        self.claim_product_creation_kind(request_id, worker_id, token, now, lease_duration, true)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn claim_product_creation_kind(
        &self,
        request_id: &str,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
        project: bool,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        let now_str = datetime_to_unix_micros(now);
        let lease_until = datetime_to_unix_micros(now + lease_duration);
        let job = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'claimed', claim_generation = claim_generation + 1,
                 claim_worker_id = ?2, claim_token = ?3, claim_lease_until_unix_micros = ?4,
                 retry_at_unix_micros = NULL, updated_at_unix_micros = ?1
             WHERE request_id = ?5
               AND EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) = ?6
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)
               AND (
                 status = 'accepted'
                 OR (status = 'retry_scheduled' AND retry_at_unix_micros <= ?1)
                 OR (status = 'claimed' AND claim_lease_until_unix_micros <= ?1)
             ) AND (published_conversation_id IS NULL OR EXISTS (
                 SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id
             )) RETURNING request_id, product_conversation_id, cwd, objective, objective_origin, objective_slack_request_id, objective_source_instance_id, objective_source_product_conversation_id, objective_source_transcript_id, objective_source_message_id, objective_source_tool_use_id, model, effort, access_plan, workspace,
                 llm_language, status, provisioning_stage, stage_updated_at_unix_micros,
                 accepted_at_unix_micros, updated_at_unix_micros,
                 attempt_count, claim_generation, claim_worker_id, claim_token,
                 claim_lease_until_unix_micros, retry_at_unix_micros, delivery_attempt_count,
                 delivery_retry_at_unix_micros, pin_exact_checkout_oid, pin_logical_base,
                 pin_freshness, staging_path, staging_repo_root, staging_exact_oid,
                 published_product_id, published_conversation_id, last_error,
                 cancelled_at_unix_micros, deletion_requested_at_unix_micros,
                 COALESCE((
                     SELECT json_group_array(json_object('ordinal', image.ordinal, 'media_type', image.media_type, 'data', image.data))
                     FROM (
                         SELECT ordinal, media_type, data FROM product_creation_job_images
                         WHERE product_creation_job_images.request_id = product_creation_jobs.request_id
                         ORDER BY ordinal
                     ) image
                 ), '[]') AS images_json,
                 (SELECT COALESCE(json_group_array(json_object('ordinal', f.ordinal, 'media_type', f.media_type, 'data_sha256', f.data_sha256)), '[]') FROM
                     (SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = product_creation_jobs.request_id ORDER BY ordinal) f) AS image_identity_json,
                 EXISTS(SELECT 1 FROM product_creation_retired_images WHERE request_id = product_creation_jobs.request_id) AS images_retired",
        )
        .bind(now_str)
        .bind(worker_id)
        .bind(token)
        .bind(lease_until)
        .bind(request_id)
        .bind(project)
        .fetch_optional(&self.pool)
        .await?
        .map(parse_product_creation_job_row)
        .transpose()?;
        let Some(job) = job else {
            return Ok(None);
        };
        let generation = job.claim_generation;
        Ok(Some(ClaimedProductCreationJob {
            claim: ProductCreationClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation,
                lease_until: unix_micros_to_datetime(lease_until)?,
            },
            job,
        }))
    }

    pub async fn claimed_project_git_root(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
    ) -> DbResult<(String, crate::project_root_observation::CheckoutIdentity)> {
        type IdentityRow = (String, Option<String>, Option<String>, Option<String>);
        let now = self.product_creation_fence_now();
        let row: Option<IdentityRow> = sqlx::query_as(
            "SELECT r.resolved_path, r.checkout_identity, r.git_dir_identity, r.common_dir_identity FROM product_creation_project_roots r
            JOIN product_creation_projects p ON p.request_id = r.request_id
            JOIN product_creation_jobs j ON j.request_id = r.request_id
            WHERE r.request_id = ?1 AND r.ordinal = ?2 AND r.kind = 'git_checkout'
              AND p.git_policy = 'managed' AND j.status = 'claimed' AND j.claim_generation = ?3
              AND j.claim_worker_id = ?4 AND j.claim_token = ?5 AND j.claim_lease_until_unix_micros > ?6")
            .bind(request_id).bind(ordinal).bind(claim.generation).bind(&claim.worker_id)
            .bind(&claim.token).bind(now).fetch_optional(&self.pool).await?;
        match row {
            Some((path, Some(checkout), Some(git_dir), Some(common_dir))) => Ok((
                path,
                crate::project_root_observation::CheckoutIdentity {
                    checkout,
                    git_dir,
                    common_dir,
                },
            )),
            Some(_) => Err(DbError::Serialization(
                "Project checkout identity is unknown".into(),
            )),
            None => Err(DbError::ProductCreationClaimLost),
        }
    }

    /// Read or durably establish a managed Project root's start and reservation.
    #[allow(clippy::too_many_arguments)]
    pub async fn project_root_start(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        candidate: Option<(&str, &str, &str)>,
    ) -> DbResult<Option<(String, String, String)>> {
        let (path, expected) = self
            .claimed_project_git_root(request_id, ordinal, claim)
            .await?;
        crate::project_root_observation::verify_checkout_identity(
            std::path::Path::new(&path),
            &expected,
        )
        .map_err(DbError::Serialization)?;
        let (mut tx, custody) = input_custody::reservation_preflight(&self.pool, |snapshot| {
            candidate.map_or(Ok(false), |(_, _, path)| {
                snapshot.parent_first_target_conflicts(request_id, std::path::Path::new(path))
            })
        })
        .await?;
        let now = self.product_creation_fence_now();
        let root: Option<(String,)> = sqlx::query_as(
            "SELECT r.resolved_path FROM product_creation_project_roots r
             JOIN product_creation_projects p ON p.request_id = r.request_id
             JOIN product_creation_jobs j ON j.request_id = r.request_id
             WHERE r.request_id = ?1 AND r.ordinal = ?2 AND r.kind = 'git_checkout'
               AND p.git_policy = 'managed' AND j.status = 'claimed'
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = r.request_id)
               AND j.claim_generation = ?3 AND j.claim_worker_id = ?4 AND j.claim_token = ?5
               AND j.claim_lease_until_unix_micros > ?6 AND j.published_product_id IS NULL
               AND j.published_conversation_id IS NULL",
        )
        .bind(request_id)
        .bind(ordinal)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((repository,)) = root else {
            return Err(DbError::ProductCreationClaimLost);
        };
        let existing: Option<(String, String, String, String, String)> = sqlx::query_as(
            "SELECT s.exact_checkout_oid, s.logical_base, r.resource_identity, r.repository_identity, r.status
             FROM product_creation_project_root_starts s
             JOIN product_creation_resource_reservations r ON r.id = s.reservation_id
             WHERE s.request_id = ?1 AND s.ordinal = ?2 AND r.request_id = ?1",
        )
        .bind(request_id)
        .bind(ordinal)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((oid, base, path, stored_repository, status)) = existing {
            if stored_repository != repository || status != "reserved" {
                return Err(DbError::Serialization(
                    "Project root reservation requires reconciliation".into(),
                ));
            }
            let id = format!("{request_id}:project-root:{ordinal}");
            let changed = sqlx::query("UPDATE product_creation_resource_reservations SET generation = ?1, updated_at_unix_micros = ?2 WHERE id = ?3 AND request_id = ?4 AND status = 'reserved'")
                .bind(claim.generation).bind(now).bind(id).bind(request_id).execute(&mut *tx).await?;
            if changed.rows_affected() != 1 {
                return Err(DbError::ProductCreationClaimLost);
            }
            tx.commit().await?;
            return Ok(Some((oid, base, path)));
        }
        let Some((oid, base, path)) = candidate else {
            tx.commit().await?;
            return Ok(None);
        };
        if !matches!(oid.len(), 40 | 64)
            || !oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || base.trim().is_empty()
            || path.trim().is_empty()
        {
            return Err(DbError::ProductCreationIntentInvalid(
                "invalid Project root start".into(),
            ));
        }
        if custody.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "Project destination conflicts with parent-first workspace custody".into(),
            ));
        }
        Self::require_checkout_root_preparation(&mut tx, request_id, ordinal, claim, path).await?;
        let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_project_effect_admissions WHERE resource_identity = ?1) OR EXISTS(SELECT 1 FROM project_unowned_preparations WHERE destination = ?1 OR request_id = ?2)")
            .bind(path).bind(request_id).fetch_one(&mut *tx).await?;
        if occupied {
            return Err(DbError::Serialization(
                "Project destination has an unresolved effect".into(),
            ));
        }
        let id = format!("{request_id}:project-root:{ordinal}");
        sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES (?1, ?2, ?3, ?4, ?5, 'reserved', ?6, ?6)")
            .bind(&id).bind(request_id).bind(claim.generation).bind(&repository).bind(path).bind(now)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES (?1, ?2, ?3, ?4, ?5)")
            .bind(request_id).bind(ordinal).bind(oid).bind(base).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some((oid.into(), base.into(), path.into())))
    }

    async fn require_checkout_root_preparation(
        tx: &mut sqlx::SqliteConnection,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        path: &str,
    ) -> DbResult<()> {
        let invalid_checkout_root: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id=?1 AND p.checkout_is_root=1 AND NOT (?2=0 AND p.destination=?3 AND p.directory_identity IS NULL AND p.custody_identity IS NOT NULL AND p.generation=?4 AND p.worker_id=?5 AND p.claim_token=?6))")
            .bind(request_id).bind(ordinal).bind(path).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).fetch_one(tx).await?;
        if invalid_checkout_root {
            return Err(DbError::Serialization(
                "Project checkout root does not match preparation".into(),
            ));
        }
        Ok(())
    }

    pub async fn claim_next_product_creation(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        self.claim_next_product_creation_with_managed(worker_id, token, now, lease_duration, true)
            .await
    }

    pub async fn claim_next_product_creation_with_managed(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
        managed_enabled: bool,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        let now_str = datetime_to_unix_micros(now);
        let lease_until = datetime_to_unix_micros(now + lease_duration);
        let job = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'claimed',
                 claim_generation = claim_generation + 1,
                 claim_worker_id = ?1,
                 claim_token = ?2,
                 claim_lease_until_unix_micros = ?3,
                 retry_at_unix_micros = NULL,
                 updated_at_unix_micros = ?4
             WHERE request_id = (
                 SELECT request_id FROM product_creation_jobs
                 WHERE (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?5)
                   AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
                   AND (?6 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
                   AND (status = 'accepted'
                    OR (status = 'retry_scheduled' AND retry_at_unix_micros <= ?4)
                    OR (status = 'claimed' AND claim_lease_until_unix_micros <= ?4))
                   AND (published_conversation_id IS NULL OR EXISTS (
                     SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id
                   ))
                 ORDER BY CASE status WHEN 'accepted' THEN accepted_at_unix_micros ELSE retry_at_unix_micros END ASC,
                          accepted_at_unix_micros ASC, request_id ASC
                 LIMIT 1
             )
             RETURNING request_id, product_conversation_id, cwd, objective, objective_origin, objective_slack_request_id, objective_source_instance_id, objective_source_product_conversation_id, objective_source_transcript_id, objective_source_message_id, objective_source_tool_use_id, model, effort, access_plan, workspace,
                 llm_language, status, provisioning_stage, stage_updated_at_unix_micros,
                 accepted_at_unix_micros, updated_at_unix_micros,
                 attempt_count, claim_generation, claim_worker_id, claim_token,
                 claim_lease_until_unix_micros, retry_at_unix_micros, delivery_attempt_count,
                 delivery_retry_at_unix_micros, pin_exact_checkout_oid, pin_logical_base,
                 pin_freshness, staging_path, staging_repo_root, staging_exact_oid,
                 published_product_id, published_conversation_id, last_error,
                 cancelled_at_unix_micros, deletion_requested_at_unix_micros,
                 COALESCE((
                     SELECT json_group_array(json_object('ordinal', image.ordinal, 'media_type', image.media_type, 'data', image.data))
                     FROM (
                         SELECT ordinal, media_type, data FROM product_creation_job_images
                         WHERE product_creation_job_images.request_id = product_creation_jobs.request_id
                         ORDER BY ordinal
                     ) image
                 ), '[]') AS images_json,
                 (SELECT COALESCE(json_group_array(json_object('ordinal', f.ordinal, 'media_type', f.media_type, 'data_sha256', f.data_sha256)), '[]') FROM
                     (SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = product_creation_jobs.request_id ORDER BY ordinal) f) AS image_identity_json,
                 EXISTS(SELECT 1 FROM product_creation_retired_images WHERE request_id = product_creation_jobs.request_id) AS images_retired",
        )
        .bind(worker_id)
        .bind(token)
        .bind(lease_until)
        .bind(now_str)
        .bind(self.private_worker_project_request())
        .bind(managed_enabled)
        .fetch_optional(&self.pool)
        .await?
        .map(parse_product_creation_job_row)
        .transpose()?;
        let Some(job) = job else {
            return Ok(None);
        };
        Ok(Some(ClaimedProductCreationJob {
            claim: ProductCreationClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation: job.claim_generation,
                lease_until: unix_micros_to_datetime(lease_until)?,
            },
            job,
        }))
    }

    pub async fn product_creation_source_identity(
        &self,
        request_id: &str,
    ) -> DbResult<Option<(String, crate::project_root_observation::CheckoutIdentity)>> {
        let row: Option<(String, String, String, String)> = sqlx::query_as(
            "SELECT source_root, checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_source_identities WHERE request_id = ?1",
        )
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(root, checkout, git_dir, common_dir)| {
            (
                root,
                crate::project_root_observation::CheckoutIdentity {
                    checkout,
                    git_dir,
                    common_dir,
                },
            )
        }))
    }

    pub async fn pin_product_creation_with_source(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        oid: &str,
        base: &str,
        source_root: &str,
        identity: &crate::project_root_observation::CheckoutIdentity,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = unix_micros_now();
        let result = crate::list_write::query(
            "UPDATE product_creation_jobs SET pin_exact_checkout_oid = ?2, pin_logical_base = ?3, pin_freshness = 'fresh', updated_at_unix_micros = ?4
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?5 AND claim_worker_id = ?6 AND claim_token = ?7 AND claim_lease_until_unix_micros > ?4
               AND pin_exact_checkout_oid IS NULL AND pin_logical_base IS NULL AND pin_freshness IS NULL
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id).bind(oid).bind(base).bind(now).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
        .execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query("INSERT INTO product_creation_source_identities (request_id, source_root, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, ?2, ?3, ?4, ?5)")
            .bind(request_id).bind(source_root).bind(&identity.checkout).bind(&identity.git_dir).bind(&identity.common_dir)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    #[cfg(test)]
    pub async fn pin_product_creation_once(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        exact_checkout_oid: &str,
        logical_base: &str,
        freshness: &str,
    ) -> DbResult<ProductCreationPinOutcome> {
        let existing = self
            .load_product_creation_job(request_id)
            .await?
            .ok_or_else(|| DbError::Sqlx(sqlx::Error::RowNotFound))?;
        if existing.pin_exact_checkout_oid.is_some()
            || existing.pin_logical_base.is_some()
            || existing.pin_freshness.is_some()
        {
            if existing.pin_exact_checkout_oid.as_deref() == Some(exact_checkout_oid)
                && existing.pin_logical_base.as_deref() == Some(logical_base)
                && existing.pin_freshness.as_deref() == Some(freshness)
            {
                return Ok(ProductCreationPinOutcome::Same(existing));
            }
            return Ok(ProductCreationPinOutcome::Conflict(existing));
        }
        let now = unix_micros_now();
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET pin_exact_checkout_oid = ?2,
                 pin_logical_base = ?3,
                 pin_freshness = ?4,
                 updated_at_unix_micros = ?5
             WHERE request_id = ?1
               AND status = 'claimed'
               AND claim_generation = ?6
               AND claim_worker_id = ?7
               AND claim_token = ?8
               AND claim_lease_until_unix_micros > ?5
               AND pin_exact_checkout_oid IS NULL
               AND pin_logical_base IS NULL
               AND pin_freshness IS NULL
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .bind(exact_checkout_oid)
        .bind(logical_base)
        .bind(freshness)
        .bind(now)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .execute(&self.pool)
        .await?;
        let current = self
            .load_product_creation_job(request_id)
            .await?
            .ok_or_else(|| {
                DbError::Serialization("pinned product creation job missing".to_string())
            })?;
        if updated.rows_affected() == 1 {
            Ok(ProductCreationPinOutcome::Pinned(current))
        } else {
            Ok(ProductCreationPinOutcome::Conflict(current))
        }
    }

    pub async fn advance_product_creation_provisioning_stage(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        stage: ProductCreationProvisioningStage,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET stage_updated_at_unix_micros = CASE
                     WHEN provisioning_stage = ?1 THEN stage_updated_at_unix_micros ELSE ?2 END,
                 updated_at_unix_micros = CASE
                     WHEN provisioning_stage = ?1 THEN updated_at_unix_micros
                     ELSE MAX(updated_at_unix_micros, ?2) END,
                 provisioning_stage = ?1
             WHERE request_id = ?3 AND status IN ('claimed', 'delivery_pending')
               AND claim_generation = ?4 AND claim_worker_id = ?5 AND claim_token = ?6
               AND claim_lease_until_unix_micros > ?2
               AND stage_updated_at_unix_micros <= ?2
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND (provisioning_stage = ?1 OR
                    (provisioning_stage = ?7 AND
                     ?1 NOT IN ('bootstrap_initial_turn', 'finalize_publication')))",
        )
        .bind(stage.as_str())
        .bind(now)
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(
            stage
                .predecessor()
                .map(ProductCreationProvisioningStage::as_str),
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn product_creation_claim_is_live(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_jobs
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?4
               AND claim_lease_until_unix_micros > ?5",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(datetime_to_unix_micros(now))
        .fetch_one(&self.pool)
        .await?;
        Ok(exists == 1)
    }

    pub async fn defer_contended_product_creation(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'retry_scheduled', claim_worker_id = NULL, claim_token = NULL,
                 claim_lease_until_unix_micros = NULL, retry_at_unix_micros = ?4,
                 updated_at_unix_micros = ?5
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?6
               AND claim_lease_until_unix_micros > ?5
               AND NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(datetime_to_unix_micros(now + chrono::Duration::seconds(30)))
        .bind(datetime_to_unix_micros(now))
        .bind(&claim.token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn schedule_product_creation_retry(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        error: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let current_attempt_count: Option<i64> = sqlx::query_scalar(
            "SELECT attempt_count FROM product_creation_jobs
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?4
               AND claim_lease_until_unix_micros > ?5
                   AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(datetime_to_unix_micros(now))
        .fetch_optional(&self.pool)
        .await?;
        let Some(current_attempt_count) = current_attempt_count else {
            return Ok(false);
        };
        let Some(retry_at) = next_product_creation_retry_at(current_attempt_count, now) else {
            let updated = crate::list_write::query(
                "UPDATE product_creation_jobs
                 SET status = 'failed', claim_worker_id = NULL, claim_token = NULL,
                     claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL,
                     last_error = ?4, updated_at_unix_micros = ?5
                 WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
                   AND claim_worker_id = ?3 AND claim_token = ?6
                   AND claim_lease_until_unix_micros > ?5
                   AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
            )
            .bind(request_id)
            .bind(claim.generation)
            .bind(&claim.worker_id)
            .bind(error)
            .bind(datetime_to_unix_micros(now))
            .bind(&claim.token)
            .execute(&self.pool)
            .await?;
            return Ok(updated.rows_affected() == 1);
        };
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'retry_scheduled', attempt_count = attempt_count + 1,
                 claim_worker_id = NULL, claim_token = NULL,
                 claim_lease_until_unix_micros = NULL, retry_at_unix_micros = ?4,
                 last_error = ?5, updated_at_unix_micros = ?6
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?7
               AND claim_lease_until_unix_micros > ?6
               AND attempt_count = ?8 AND attempt_count < ?9
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(datetime_to_unix_micros(retry_at))
        .bind(error)
        .bind(datetime_to_unix_micros(now))
        .bind(&claim.token)
        .bind(current_attempt_count)
        .bind(PRODUCT_CREATION_MAX_ATTEMPTS)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn append_product_creation_steering_entry(
        &self,
        delivery: &ClaimedProductCreationJob,
        entry: &phoenix_core::domain::sm_event::SteerEntry,
        request_fingerprint: &str,
    ) -> DbResult<usize> {
        self.append_product_creation_steering_entry_inner(
            delivery,
            entry,
            request_fingerprint,
            || {},
        )
        .await
    }

    async fn append_product_creation_steering_entry_inner(
        &self,
        delivery: &ClaimedProductCreationJob,
        entry: &phoenix_core::domain::sm_event::SteerEntry,
        request_fingerprint: &str,
        after_append: impl FnOnce() + Send,
    ) -> DbResult<usize> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(classify_delivery_begin_error)?;
        let now = self.product_creation_fence_now();
        let conversation_id: Option<String> = sqlx::query_scalar(
            "SELECT j.published_conversation_id FROM product_creation_jobs j
             JOIN conversations c ON c.id = j.published_conversation_id
             WHERE j.request_id = ?1 AND j.status = 'delivery_pending'
               AND j.claim_generation = ?2 AND j.claim_worker_id = ?3 AND j.claim_token = ?4
               AND j.claim_lease_until_unix_micros > ?5
               AND j.provisioning_stage = 'bootstrap_initial_turn'
               AND j.product_conversation_id = ?6 AND j.published_product_id = ?6
               AND c.product_conversation_id = ?6 AND j.published_conversation_id = ?7
               AND (NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id)
                    OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id AND m.delivery_claim_state = 'delivery'))
               AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = j.request_id)
                    OR EXISTS (SELECT 1 FROM valid_project_workspace_bindings b
                               WHERE b.request_id = j.request_id AND b.work_scope_id = c.work_scope_id))",
        )
        .bind(&delivery.job.request_id)
        .bind(delivery.claim.generation)
        .bind(&delivery.claim.worker_id)
        .bind(&delivery.claim.token)
        .bind(now)
        .bind(delivery.job.product_conversation_id.as_str())
        .bind(&delivery.job.published_conversation_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(conversation_id) = conversation_id else {
            return Err(DbError::ProductCreationClaimLost);
        };
        if entry.message_id != delivery.job.request_id {
            return Err(DbError::ProductCreationClaimLost);
        }
        let position = self
            .append_steering_entry_tx(&mut tx, &conversation_id, entry, request_fingerprint)
            .await?;
        after_append();
        let claim_is_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id = ?1
               AND status = 'delivery_pending' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?4
               AND claim_lease_until_unix_micros > ?5)",
        )
        .bind(&delivery.job.request_id)
        .bind(delivery.claim.generation)
        .bind(&delivery.claim.worker_id)
        .bind(&delivery.claim.token)
        .bind(self.product_creation_fence_now())
        .fetch_one(&mut *tx)
        .await?;
        if !claim_is_live {
            return Err(DbError::ProductCreationClaimLost);
        }
        tx.commit().await?;
        Ok(position)
    }

    pub async fn renew_product_creation_claim(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<bool> {
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET claim_lease_until_unix_micros = ?1,
                 updated_at_unix_micros = ?2
             WHERE request_id = ?3 AND status IN ('claimed', 'delivery_pending')
               AND claim_generation = ?4
               AND claim_worker_id = ?5 AND claim_token = ?6
               AND claim_lease_until_unix_micros > ?2
               AND (status = 'claimed' OR EXISTS (SELECT 1 FROM conversations c
                    WHERE c.id = product_creation_jobs.published_conversation_id))",
        )
        .bind(datetime_to_unix_micros(now + lease_duration))
        .bind(datetime_to_unix_micros(now))
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn schedule_product_creation_delivery_retry(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        delivery_error: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        self.schedule_product_creation_delivery_retry_inner(
            request_id,
            claim,
            delivery_error,
            now,
            || {},
            || {},
        )
        .await
    }

    async fn schedule_product_creation_delivery_retry_inner(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        delivery_error: &str,
        now: DateTime<Utc>,
        after_begin: impl FnOnce() + Send,
        before_update: impl FnOnce() + Send,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        after_begin();
        let Some(record) = Self::get_product_creation_job_on(&mut tx, request_id).await? else {
            return Ok(false);
        };
        if record.status != "delivery_pending" {
            return Ok(false);
        }
        let managed: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM managed_project_members WHERE request_id = ?1)",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        let fence_now = if managed {
            self.product_creation_fence_now()
        } else {
            datetime_to_unix_micros(now)
        };
        let exhausted = record.delivery_attempt_count >= PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS;
        let next_attempt = if exhausted || managed {
            record.delivery_attempt_count
        } else {
            record.delivery_attempt_count + 1
        };
        let delay_seconds = match if managed {
            next_attempt + 1
        } else {
            next_attempt
        } {
            2 => 2,
            3 => 10,
            _ => 30,
        };
        before_update();
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET delivery_attempt_count = ?2,
                 status = CASE WHEN ?3 THEN 'delivery_failed' ELSE status END,
                 delivery_retry_at_unix_micros = CASE WHEN ?3 THEN NULL ELSE ?4 END,
                 claim_worker_id = NULL,
                 claim_token = NULL,
                 claim_lease_until_unix_micros = NULL,
                 last_error = ?5,
                 updated_at_unix_micros = ?6
             WHERE request_id = ?1 AND status = 'delivery_pending'
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id)
               AND delivery_attempt_count = ?7 AND claim_generation = ?8
               AND claim_worker_id = ?9 AND claim_token = ?10
               AND claim_lease_until_unix_micros > ?11
               AND (NOT ?3 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))",
        )
        .bind(request_id)
        .bind(next_attempt)
        .bind(exhausted)
        .bind(fence_now + chrono::Duration::seconds(delay_seconds).num_microseconds().expect("bounded retry delay"))
        .bind(delivery_error)
        .bind(fence_now)
        .bind(record.delivery_attempt_count)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(if managed { self.product_creation_fence_now() } else { fence_now })
        .execute(&mut *tx)
        .await?;
        let scheduled = updated.rows_affected() == 1;
        tx.commit().await?;
        Ok(scheduled)
    }

    pub async fn managed_delivery_reconciliation_only(
        &self,
        claimed: &ClaimedProductCreationJob,
    ) -> DbResult<bool> {
        let state: Option<String> = sqlx::query_scalar(
            "SELECT m.delivery_claim_state FROM managed_project_members m
             JOIN product_creation_jobs j ON j.request_id = m.request_id
             WHERE j.request_id = ?1 AND j.status = 'delivery_pending'
               AND j.claim_generation = ?2 AND j.claim_worker_id = ?3 AND j.claim_token = ?4
               AND j.claim_lease_until_unix_micros > ?5",
        )
        .bind(&claimed.job.request_id)
        .bind(claimed.claim.generation)
        .bind(&claimed.claim.worker_id)
        .bind(&claimed.claim.token)
        .bind(self.product_creation_fence_now())
        .fetch_optional(&self.pool)
        .await?;
        match state.as_deref() {
            Some("delivery") => Ok(false),
            Some("reconcile") => Ok(true),
            _ => Err(DbError::ProductCreationClaimLost),
        }
    }

    async fn classify_creation_acceptance_tx(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        conversation_id: &str,
        request_id: &str,
    ) -> DbResult<CreationAcceptanceEvidence> {
        let receipt: Option<Option<String>> = sqlx::query_scalar(
            "SELECT request_fingerprint FROM steering_acceptance_receipts WHERE conversation_id = ?1 AND message_id = ?2",
        ).bind(conversation_id).bind(request_id).fetch_optional(&mut **tx).await?;
        let (queued, materialized, foreign): (bool, bool, bool) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM steering_messages WHERE conversation_id = ?1 AND message_id = ?2),
                    EXISTS(SELECT 1 FROM messages WHERE conversation_id = ?1 AND message_id = ?2),
                    EXISTS(SELECT 1 FROM steering_acceptance_receipts WHERE conversation_id <> ?1 AND message_id = ?2)
                    OR EXISTS(SELECT 1 FROM steering_messages WHERE conversation_id <> ?1 AND message_id = ?2)
                    OR EXISTS(SELECT 1 FROM messages WHERE conversation_id <> ?1 AND message_id = ?2)",
        ).bind(conversation_id).bind(request_id).fetch_one(&mut **tx).await?;
        if foreign || (queued && materialized) {
            return Ok(CreationAcceptanceEvidence::Ambiguous);
        }
        if receipt.as_ref().and_then(Option::as_deref)
            == Some(format!("product-create:{request_id}").as_str())
        {
            Ok(CreationAcceptanceEvidence::Exact)
        } else if receipt.is_none() && !queued && !materialized {
            Ok(CreationAcceptanceEvidence::Absent)
        } else {
            Ok(CreationAcceptanceEvidence::Ambiguous)
        }
    }

    #[cfg(unix)]
    pub async fn settle_exhausted_managed_delivery(
        &self,
        claimed: &ClaimedProductCreationJob,
    ) -> DbResult<ManagedDeliverySettlement> {
        let verified_destination = match self
            .verify_project_workspace_for_delivery(&claimed.job.request_id, &claimed.claim)
            .await
        {
            Ok(destination) => Some(destination),
            Err(DbError::ProductCreationClaimLost) => {
                return Ok(ManagedDeliverySettlement::ClaimLost)
            }
            Err(DbError::Serialization(_) | DbError::Sqlx(sqlx::Error::RowNotFound)) => None,
            Err(error) => return Err(error),
        };
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let current = Self::get_product_creation_job_on(&mut tx, &claimed.job.request_id).await?;
        let Some(job) = current else {
            return Ok(ManagedDeliverySettlement::ClaimLost);
        };
        let authorized: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM product_creation_jobs j JOIN managed_project_members m ON m.request_id = j.request_id
             WHERE j.request_id = ?1 AND j.status = 'delivery_pending' AND j.claim_generation = ?2
               AND j.claim_worker_id = ?3 AND j.claim_token = ?4 AND j.claim_lease_until_unix_micros > ?5
               AND j.delivery_attempt_count >= ?6 AND m.delivery_claim_state IN ('delivery', 'reconcile'))",
        ).bind(&job.request_id).bind(claimed.claim.generation).bind(&claimed.claim.worker_id)
            .bind(&claimed.claim.token).bind(now).bind(PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS)
            .fetch_one(&mut *tx).await?;
        if !authorized {
            return Ok(ManagedDeliverySettlement::ClaimLost);
        }
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM product_creation_jobs j JOIN valid_project_workspace_bindings b ON b.request_id = j.request_id
               JOIN conversations c ON c.work_scope_id = b.work_scope_id AND c.id = j.published_conversation_id
               WHERE j.request_id = ?1 AND j.provisioning_stage = 'bootstrap_initial_turn'
                 AND j.stage_updated_at_unix_micros <= ?2 AND c.archived = 1
                 AND c.product_conversation_id = j.product_conversation_id AND j.published_product_id = j.product_conversation_id
                 AND b.destination = ?3)",
        ).bind(&job.request_id).bind(now).bind(&verified_destination).fetch_one(&mut *tx).await?;
        let conversation_id = job.published_conversation_id.as_deref().unwrap_or("");
        let evidence =
            Self::classify_creation_acceptance_tx(&mut tx, conversation_id, &job.request_id)
                .await?;
        let admissible = if valid {
            crate::product_admission::admit_product_conversation_operation_tx(
                &mut tx,
                conversation_id,
            )
            .await?
            .is_accepted()
        } else {
            false
        };
        let settlement = match (
            valid && admissible && job.intent == claimed.job.intent,
            evidence,
        ) {
            (true, CreationAcceptanceEvidence::Exact) => ManagedDeliverySettlement::Published,
            (true, CreationAcceptanceEvidence::Absent) => ManagedDeliverySettlement::Exhausted,
            _ => ManagedDeliverySettlement::Ambiguous,
        };
        let (status, stage, error) = match settlement {
            ManagedDeliverySettlement::Published => ("published", "finalize_publication", None),
            ManagedDeliverySettlement::Exhausted => (
                "delivery_failed",
                "bootstrap_initial_turn",
                Some("managed delivery attempts exhausted before objective acceptance"),
            ),
            ManagedDeliverySettlement::Ambiguous => (
                "delivery_failed",
                "bootstrap_initial_turn",
                Some("managed delivery requires reconciliation; retry is disabled"),
            ),
            ManagedDeliverySettlement::ClaimLost => unreachable!(),
        };
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs SET status = ?1, provisioning_stage = ?2,
                 stage_updated_at_unix_micros = CASE WHEN ?1 = 'published' THEN ?3 ELSE stage_updated_at_unix_micros END,
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL,
                 delivery_retry_at_unix_micros = NULL, last_error = ?4, updated_at_unix_micros = MAX(updated_at_unix_micros, ?3)
             WHERE request_id = ?5 AND status = 'delivery_pending' AND claim_generation = ?6
               AND claim_worker_id = ?7 AND claim_token = ?8 AND claim_lease_until_unix_micros > ?3",
        ).bind(status).bind(stage).bind(self.product_creation_fence_now()).bind(error).bind(&job.request_id)
            .bind(claimed.claim.generation).bind(&claimed.claim.worker_id).bind(&claimed.claim.token)
            .execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Ok(ManagedDeliverySettlement::ClaimLost);
        }
        if settlement == ManagedDeliverySettlement::Ambiguous {
            sqlx::query("UPDATE managed_project_members SET delivery_claim_state = 'ambiguous' WHERE request_id = ?1")
                .bind(&job.request_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(settlement)
    }

    pub async fn mark_product_creation_cleanup_ambiguous(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        cleanup_error: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'cleanup_ambiguous', claim_worker_id = NULL, claim_token = NULL,
                 claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL,
                 last_error = ?4, updated_at_unix_micros = ?5
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?6
               AND claim_lease_until_unix_micros > ?5
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(cleanup_error)
        .bind(datetime_to_unix_micros(now))
        .bind(&claim.token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn publish_product_creation_atomically(
        &self,
        input: &ProductCreationPublishInput,
    ) -> DbResult<bool> {
        self.publish_product_creation_inner(input, None, false)
            .await
    }

    #[cfg(all(unix, feature = "test-support"))]
    pub async fn publish_prepared_project_for_qualification(
        &self,
        input: &ProductCreationPublishInput,
    ) -> DbResult<bool> {
        self.stage_prepared_project(input).await
    }

    #[cfg(unix)]
    pub async fn stage_prepared_project(
        &self,
        input: &ProductCreationPublishInput,
    ) -> DbResult<bool> {
        let destination = self
            .read_prepared_project_workspace(&input.request_id, &input.claim)
            .await?;
        if !matches!(&input.environment, EnvironmentContext::UnownedCwd { cwd } if cwd == &destination)
            || input.conversation.cwd != destination
            || !input.conversation.archived
            || !matches!(
                &input.conversation.state,
                phoenix_core::domain::sm_state::ConvState::Idle
            )
            || input.git_publication.is_some()
        {
            return Err(DbError::Serialization(
                "invalid staged Project publication".into(),
            ));
        }
        let direct: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND git_policy='direct')")
            .bind(&input.request_id).fetch_one(&self.pool).await?;
        self.publish_product_creation_inner(input, Some(&destination), direct)
            .await
    }

    async fn publish_product_creation_inner(
        &self,
        input: &ProductCreationPublishInput,
        project_destination: Option<&str>,
        direct: bool,
    ) -> DbResult<bool> {
        self.publish_product_creation_inner_impl(
            input,
            project_destination,
            direct,
            #[cfg(test)]
            false,
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn publish_product_creation_inner_impl(
        &self,
        input: &ProductCreationPublishInput,
        project_destination: Option<&str>,
        direct: bool,
        #[cfg(test)] expire_before_commit: bool,
    ) -> DbResult<bool> {
        let roots: Vec<String> = sqlx::query_scalar(
            "SELECT resolved_path FROM product_creation_project_roots WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(&input.request_id)
        .fetch_all(&self.pool)
        .await?;
        let (mut tx, custody) = input_custody::reservation_preflight(&self.pool, |reservations| {
            let mut paths: Vec<&std::path::Path> = roots.iter().map(std::path::Path::new).collect();
            if let EnvironmentContext::UnownedCwd { cwd } = &input.environment {
                paths.push(std::path::Path::new(cwd));
            }
            reservations.conflicts(&input.request_id, &paths)
        })
        .await?;
        if custody.map_err(DbError::Serialization)? {
            tx.rollback().await?;
            return Err(DbError::Serialization(
                "publication input is reserved for unpublished creation".into(),
            ));
        }
        let project: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM product_creation_projects WHERE request_id = ?1)",
        )
        .bind(&input.request_id)
        .fetch_one(&mut *tx)
        .await?;
        if project != project_destination.is_some() {
            tx.rollback().await?;
            return Err(DbError::Serialization(
                "Project publication requires a complete workspace mapping".into(),
            ));
        }
        let now = self.product_creation_fence_now();
        let claimed: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT request_id, product_conversation_id, claim_lease_until_unix_micros FROM product_creation_jobs
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?2
               AND claim_worker_id = ?3 AND claim_token = ?4
               AND claim_lease_until_unix_micros > ?5
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND ((?6 = 0 AND provisioning_stage = 'commit_metadata' AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id))
                 OR (?6 = 1 AND provisioning_stage = 'validate_intent' AND EXISTS (
                   SELECT 1 FROM project_unowned_preparations u JOIN product_creation_projects p ON p.request_id=u.request_id AND p.git_policy='direct'
                   WHERE u.request_id=product_creation_jobs.request_id AND u.destination=?7 AND u.generation=?2 AND u.worker_id=?3 AND u.claim_token=?4 AND u.directory_identity IS NOT NULL
                     AND u.checkout_link_identity IS NOT NULL AND u.shared_link_identity IS NOT NULL
                     AND product_creation_jobs.staging_path IS NULL AND product_creation_jobs.staging_repo_root IS NULL AND product_creation_jobs.staging_exact_oid IS NULL
                     AND product_creation_jobs.pin_exact_checkout_oid IS NULL AND product_creation_jobs.pin_logical_base IS NULL AND product_creation_jobs.pin_freshness IS NULL
                     AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=u.request_id OR (r.resource_identity=u.destination AND r.status <> 'released'))
                     AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts s WHERE s.request_id=u.request_id)
                     AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=u.request_id OR w.destination=u.destination)))
                 OR (?6 = 1 AND provisioning_stage = 'validate_intent' AND EXISTS (
                   SELECT 1 FROM project_supplied_preparations u JOIN product_creation_projects p ON p.request_id=u.request_id AND p.git_policy='direct'
                   WHERE u.request_id=product_creation_jobs.request_id AND u.destination=?7
                     AND ((p.expected_root_count=1 AND u.parent_identity IS NULL AND u.directory_identity IS NULL AND u.custody_identity IS NOT NULL) OR (p.expected_root_count=3 AND u.parent_identity IS NOT NULL AND u.directory_identity IS NOT NULL AND (SELECT count(*) FROM project_supplied_links l WHERE l.request_id=u.request_id)=3))
                     AND product_creation_jobs.staging_path IS NULL AND product_creation_jobs.staging_repo_root IS NULL AND product_creation_jobs.staging_exact_oid IS NULL
                     AND product_creation_jobs.pin_exact_checkout_oid IS NULL AND product_creation_jobs.pin_logical_base IS NULL AND product_creation_jobs.pin_freshness IS NULL
                     AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations r WHERE r.request_id=u.request_id OR (r.resource_identity=u.destination AND r.status <> 'released'))
                     AND NOT EXISTS (SELECT 1 FROM product_creation_project_root_starts r WHERE r.request_id=u.request_id)
                     AND NOT EXISTS (SELECT 1 FROM project_workspace_preparations w WHERE w.request_id=u.request_id OR w.destination=u.destination))))
               AND stage_updated_at_unix_micros <= ?5",
        )
        .bind(&input.request_id)
        .bind(input.claim.generation)
        .bind(&input.claim.worker_id)
        .bind(&input.claim.token)
        .bind(now)
        .bind(direct)
        .bind(project_destination)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((_, stored_product_conversation_id, lease_until)) = claimed else {
            tx.rollback().await?;
            return Ok(false);
        };
        if input.conversation.product_conversation_id.as_str() != stored_product_conversation_id {
            tx.rollback().await?;
            return Err(DbError::Serialization(
                "published conversation product id must match accepted product creation job"
                    .to_string(),
            ));
        }
        if matches!(
            input.environment,
            EnvironmentContext::CoordinatorHome { .. }
        ) {
            return Err(DbError::CoordinatorWorkScope(
                "Coordinator home is not an ordinary creation environment".to_string(),
            ));
        }
        let git_facts_match_environment = !matches!(
            (&input.environment, &input.git_publication),
            (EnvironmentContext::AllocatedWorktree { .. }, None)
                | (
                    EnvironmentContext::None | EnvironmentContext::UnownedCwd { .. },
                    Some(_)
                )
        );
        if !git_facts_match_environment {
            tx.rollback().await?;
            return Err(DbError::Serialization(
                "publication Git facts must match the environment: an allocated worktree requires them and an unowned directory carries none"
                    .to_string(),
            ));
        }
        let conversation_exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id = ?1")
                .bind(&input.conversation.id)
                .fetch_one(&mut *tx)
                .await?;
        if conversation_exists != 0 {
            return Err(DbError::Serialization(
                "published conversation identity already exists".to_string(),
            ));
        }
        let scope_id = input
            .conversation
            .attached_work_scope_id
            .as_ref()
            .ok_or_else(|| {
                DbError::Serialization("published conversation missing work scope".to_string())
            })?;
        Self::insert_work_scope_tx(
            &mut tx,
            scope_id,
            input.authority_kind,
            input.environment.clone(),
            &unix_micros_to_datetime(now)?.to_rfc3339(),
        )
        .await?;
        insert_conversation_tx(&mut tx, &input.conversation).await?;
        crate::list_write::query(
            "UPDATE conversations SET access_plan = (
                 SELECT access_plan FROM product_creation_jobs WHERE request_id = ?1
             ) WHERE id = ?2",
        )
        .bind(&input.request_id)
        .bind(&input.conversation.id)
        .execute(&mut *tx)
        .await?;
        let commit_now = self.product_creation_fence_now();
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'delivery_pending', retry_at_unix_micros = NULL, staging_path = ?2,
                 staging_repo_root = ?3, staging_exact_oid = ?4,
                 published_product_id = ?5, published_conversation_id = ?6,
                 claim_worker_id = CASE WHEN ?12 THEN NULL ELSE claim_worker_id END,
                 claim_token = CASE WHEN ?12 THEN NULL ELSE claim_token END,
                 claim_lease_until_unix_micros = CASE WHEN ?12 THEN NULL ELSE claim_lease_until_unix_micros END,
                 delivery_retry_at_unix_micros = ?7, last_error = NULL,
                 provisioning_stage = 'bootstrap_initial_turn', stage_updated_at_unix_micros = ?8,
                 updated_at_unix_micros = MAX(updated_at_unix_micros, ?8)
             WHERE request_id = ?1 AND status = 'claimed' AND claim_generation = ?9
               AND claim_worker_id = ?10 AND claim_token = ?11
               AND claim_lease_until_unix_micros > ?8
               AND ((?13 = 0 AND provisioning_stage = 'commit_metadata') OR (?13 = 1 AND provisioning_stage = 'validate_intent'))
               AND stage_updated_at_unix_micros <= ?8",
        )
        .bind(&input.request_id)
        .bind(match &input.environment {
            EnvironmentContext::AllocatedWorktree { worktree_path, .. } => {
                Some(worktree_path.as_str())
            }
            EnvironmentContext::UnownedCwd { cwd } => Some(cwd.as_str()),
            EnvironmentContext::CoordinatorHome { .. } => {
                return Err(DbError::CoordinatorWorkScope(
                    "Coordinator home cannot be published as ordinary work".to_string(),
                ));
            }
            EnvironmentContext::None => None,
        })
        .bind(
            input
                .git_publication
                .as_ref()
                .map(|facts| facts.repository_root.as_str()),
        )
        .bind(
            input
                .git_publication
                .as_ref()
                .map(|facts| facts.exact_checkout_oid.as_str()),
        )
        .bind(input.conversation.product_conversation_id.as_str())
        .bind(&input.conversation.id)
        .bind(commit_now + 2_000_000)
        .bind(commit_now)
        .bind(input.claim.generation)
        .bind(&input.claim.worker_id)
        .bind(&input.claim.token)
        .bind(project)
        .bind(direct)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Some(destination) = project_destination {
            let bound = sqlx::query(
                "UPDATE work_scopes SET project_mapping_request_id = ?1
                 WHERE id = ?2 AND cwd = ?3 AND project_mapping_request_id IS NULL
                   AND ((?7 = 0 AND EXISTS (SELECT 1 FROM project_workspace_preparations p
                       WHERE p.request_id = ?1 AND p.destination = ?3
                         AND p.generation = ?4 AND p.worker_id = ?5 AND p.claim_token = ?6))
                     OR (?7 = 0 AND EXISTS (SELECT 1 FROM project_parent_first_preparations p
                       WHERE p.request_id=?1 AND p.destination=?3 AND p.generation=?4 AND p.worker_id=?5 AND p.claim_token=?6
                         AND p.directory_identity IS NOT NULL
                         AND ((p.shared_link_identity IS NOT NULL AND EXISTS (SELECT 1 FROM product_creation_projects c WHERE c.request_id=p.request_id AND c.expected_root_count IS NOT 1))
                           OR (p.shared_link_attempted=0 AND p.shared_link_identity IS NULL AND EXISTS (SELECT 1 FROM product_creation_projects c WHERE c.request_id=p.request_id AND c.expected_root_count=1) AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=p.request_id)=1 AND (SELECT count(*) FROM product_creation_project_roots r WHERE r.request_id=p.request_id AND r.ordinal=0 AND r.kind='git_checkout')=1))))
                     OR (?7 = 1 AND EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id=?1 AND u.destination=?3
                       AND u.generation=?4 AND u.worker_id=?5 AND u.claim_token=?6
                       AND u.directory_identity IS NOT NULL AND u.checkout_link_identity IS NOT NULL AND u.shared_link_identity IS NOT NULL))
                     OR (?7 = 1 AND EXISTS (SELECT 1 FROM project_supplied_preparations u JOIN product_creation_projects p ON p.request_id=u.request_id AND p.git_policy='direct'
                       WHERE u.request_id=?1 AND u.destination=?3
                         AND ((p.expected_root_count=1 AND u.parent_identity IS NULL AND u.directory_identity IS NULL AND u.custody_destination IS NOT NULL AND u.custody_identity IS NOT NULL AND u.destination=(SELECT resolved_path FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0 AND kind='git_checkout') AND NOT EXISTS (SELECT 1 FROM project_supplied_links l WHERE l.request_id=?1))
                           OR (p.expected_root_count=3 AND u.parent_identity IS NOT NULL AND u.directory_identity IS NOT NULL AND (SELECT count(*) FROM project_supplied_links l WHERE l.request_id=?1)=3)))))",
            )
            .bind(&input.request_id)
            .bind(scope_id.as_str())
            .bind(destination)
            .bind(input.claim.generation)
            .bind(&input.claim.worker_id)
            .bind(&input.claim.token)
            .bind(direct)
            .execute(&mut *tx)
            .await?;
            if bound.rows_affected() != 1 {
                return Err(DbError::Serialization(
                    "Project workspace binding changed".into(),
                ));
            }
        }
        #[cfg(test)]
        if expire_before_commit {
            self.test_set_product_creation_now(unix_micros_to_datetime(lease_until)?);
        }
        if direct && lease_until <= self.product_creation_fence_now() {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn record_product_creation_staging(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        staging_path: &str,
        repo_root: &str,
        exact_oid: &str,
    ) -> DbResult<bool> {
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET staging_path = ?1, staging_repo_root = ?2, staging_exact_oid = ?3,
                 updated_at_unix_micros = ?4
             WHERE request_id = ?5 AND status = 'claimed' AND claim_generation = ?6
               AND claim_worker_id = ?7 AND claim_token = ?8
               AND claim_lease_until_unix_micros > ?9
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)",
        )
        .bind(staging_path)
        .bind(repo_root)
        .bind(exact_oid)
        .bind(unix_micros_now())
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(unix_micros_now())
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn claim_next_product_creation_delivery(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        self.claim_next_product_creation_delivery_with_managed(
            worker_id,
            token,
            now,
            lease_duration,
            true,
        )
        .await
    }

    pub async fn claim_next_product_creation_delivery_with_managed(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
        managed_enabled: bool,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        self.claim_next_product_creation_delivery_inner(
            worker_id,
            token,
            now,
            lease_duration,
            managed_enabled,
            || {},
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn claim_next_product_creation_delivery_inner(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
        managed_enabled: bool,
        after_begin: impl FnOnce() + Send,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        after_begin();
        let now_micros = datetime_to_unix_micros(now);
        let managed_now_micros = self.product_creation_fence_now();
        let candidate: Option<(String, i64)> = sqlx::query_as(
            "SELECT request_id, delivery_attempt_count
             FROM product_creation_jobs
             WHERE status = 'delivery_pending'
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id)
               AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?2)
               AND (?4 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id AND (m.delivery_claim_state = 'reconcile' OR (m.delivery_claim_state = 'delivery' AND product_creation_jobs.delivery_attempt_count >= 4))))
               AND (delivery_retry_at_unix_micros IS NULL OR delivery_retry_at_unix_micros <= CASE WHEN EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) THEN ?3 ELSE ?1 END)
               AND (claim_lease_until_unix_micros IS NULL OR claim_lease_until_unix_micros <= CASE WHEN EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) THEN ?3 ELSE ?1 END)
             ORDER BY delivery_retry_at_unix_micros, updated_at_unix_micros, request_id
             LIMIT 1",
        )
        .bind(now_micros)
        .bind(self.private_worker_project_request())
        .bind(managed_now_micros)
        .bind(managed_enabled)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((request_id, delivery_attempt_count)) = candidate else {
            tx.rollback().await?;
            return Ok(None);
        };
        let managed_state: Option<String> = sqlx::query_scalar(
            "SELECT delivery_claim_state FROM managed_project_members WHERE request_id = ?1",
        )
        .bind(&request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let now_micros = if managed_state.is_some() {
            managed_now_micros
        } else {
            now_micros
        };
        let lease_until = now_micros
            .checked_add(lease_duration.num_microseconds().ok_or_else(|| {
                DbError::Serialization("delivery claim duration out of range".to_string())
            })?)
            .ok_or_else(|| {
                DbError::Serialization("delivery claim lease out of range".to_string())
            })?;
        let next_attempt = match managed_state.as_deref() {
            Some("delivery") if delivery_attempt_count < PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS => {
                delivery_attempt_count + 1
            }
            _ => delivery_attempt_count,
        };
        if let Some(state) = managed_state.as_deref() {
            let next_state = if state == "reconcile"
                || (state == "delivery"
                    && delivery_attempt_count >= PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS)
            {
                "reconcile"
            } else {
                "delivery"
            };
            sqlx::query("UPDATE managed_project_members SET delivery_claim_state = ?1 WHERE request_id = ?2")
                .bind(next_state)
                .bind(&request_id)
                .execute(&mut *tx)
                .await?;
        }
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET delivery_attempt_count = ?8,
                 claim_generation = claim_generation + 1,
                 claim_worker_id = ?1,
                 claim_token = ?2,
                 claim_lease_until_unix_micros = ?3,
                 updated_at_unix_micros = ?4
             WHERE request_id = ?5 AND status = 'delivery_pending'
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id)
               AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?7)
               AND (delivery_retry_at_unix_micros IS NULL OR delivery_retry_at_unix_micros <= ?4)
               AND (claim_lease_until_unix_micros IS NULL OR claim_lease_until_unix_micros <= ?4)
               AND delivery_attempt_count = ?6",
        )
        .bind(worker_id)
        .bind(token)
        .bind(lease_until)
        .bind(now_micros)
        .bind(&request_id)
        .bind(delivery_attempt_count)
        .bind(self.private_worker_project_request())
        .bind(next_attempt)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1
            || (managed_state.is_some() && lease_until <= self.product_creation_fence_now())
        {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        let job = self
            .load_product_creation_job(&request_id)
            .await?
            .ok_or_else(|| {
                DbError::Serialization("claimed product creation delivery job missing".to_string())
            })?;
        Ok(Some(ClaimedProductCreationJob {
            claim: ProductCreationClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation: job.claim_generation,
                lease_until: unix_micros_to_datetime(lease_until)?,
            },
            job,
        }))
    }

    #[cfg(unix)]
    pub async fn claim_direct_project_delivery(
        &self,
        request_id: &str,
        worker_id: &str,
        token: &str,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now_micros = self.product_creation_fence_now();
        let lease_until = now_micros
            + lease_duration
                .num_microseconds()
                .ok_or_else(|| DbError::Serialization("invalid delivery lease".into()))?;
        let generation: Option<i64> = crate::list_write::query_scalar(
            "UPDATE product_creation_jobs SET claim_generation = claim_generation + 1,
                 claim_worker_id = ?1, claim_token = ?2, claim_lease_until_unix_micros = ?3,
                 updated_at_unix_micros = ?4
             WHERE request_id = ?5 AND status = 'delivery_pending'
               AND provisioning_stage = 'bootstrap_initial_turn'
               AND EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id AND p.git_policy = 'direct')
               AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b
                           WHERE b.request_id = product_creation_jobs.request_id)
               AND (delivery_retry_at_unix_micros IS NULL OR delivery_retry_at_unix_micros <= ?4)
               AND (claim_lease_until_unix_micros IS NULL OR claim_lease_until_unix_micros <= ?4)
             RETURNING claim_generation",
        )
        .bind(worker_id)
        .bind(token)
        .bind(lease_until)
        .bind(now_micros)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(generation) = generation else {
            tx.rollback().await?;
            return Ok(None);
        };
        tx.commit().await?;
        let job = self
            .load_product_creation_job(request_id)
            .await?
            .ok_or_else(|| {
                DbError::Serialization("claimed Project delivery job missing".to_string())
            })?;
        if job.claim_generation != generation {
            return Ok(None);
        }
        Ok(Some(ClaimedProductCreationJob {
            claim: ProductCreationClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation,
                lease_until: unix_micros_to_datetime(lease_until)?,
            },
            job,
        }))
    }

    #[cfg(all(unix, feature = "test-support"))]
    pub async fn claim_project_delivery_for_qualification(
        &self,
        request_id: &str,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ClaimedProductCreationJob>> {
        let now_micros = datetime_to_unix_micros(now);
        let lease_until = datetime_to_unix_micros(now + lease_duration);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let generation: Option<i64> = crate::list_write::query_scalar(
            "UPDATE product_creation_jobs SET claim_generation = claim_generation + 1,
                 claim_worker_id = ?1, claim_token = ?2, claim_lease_until_unix_micros = ?3,
                 updated_at_unix_micros = ?4
             WHERE request_id = ?5 AND status = 'delivery_pending'
               AND provisioning_stage = 'bootstrap_initial_turn'
               AND EXISTS (SELECT 1 FROM valid_project_workspace_bindings b
                           WHERE b.request_id = product_creation_jobs.request_id)
               AND (delivery_retry_at_unix_micros IS NULL OR delivery_retry_at_unix_micros <= ?4)
               AND (claim_lease_until_unix_micros IS NULL OR claim_lease_until_unix_micros <= ?4)
             RETURNING claim_generation",
        )
        .bind(worker_id)
        .bind(token)
        .bind(lease_until)
        .bind(now_micros)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(generation) = generation else {
            tx.rollback().await?;
            return Ok(None);
        };
        tx.commit().await?;
        let job = self
            .load_product_creation_job(request_id)
            .await?
            .ok_or_else(|| {
                DbError::Serialization("claimed Project delivery job missing".to_string())
            })?;
        if job.claim_generation != generation {
            return Ok(None);
        }
        Ok(Some(ClaimedProductCreationJob {
            claim: ProductCreationClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation,
                lease_until: unix_micros_to_datetime(lease_until)?,
            },
            job,
        }))
    }

    pub async fn retry_failed_product_creation_delivery(&self, request_id: &str) -> DbResult<bool> {
        self.retry_failed_product_creation_delivery_with_managed(request_id, true)
            .await
    }

    pub async fn retry_failed_product_creation_delivery_with_managed(
        &self,
        request_id: &str,
        managed_enabled: bool,
    ) -> DbResult<bool> {
        let now = unix_micros_now();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'delivery_pending', delivery_attempt_count = 1,
                 delivery_retry_at_unix_micros = ?1, updated_at_unix_micros = ?1
             WHERE request_id = ?2 AND status = 'delivery_failed'
               AND objective_origin <> 'federated_conversation'
               AND NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id AND m.delivery_claim_state = 'ambiguous')
               AND (?3 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
               AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id)
                    OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id)
               AND EXISTS (
                 SELECT 1 FROM product_conversations product
                 WHERE product.id = product_creation_jobs.published_product_id
                   AND product.kind = 'ordinary'
                   AND product.ordinary_lifecycle = 'open'
               )",
        )
        .bind(now)
        .bind(request_id)
        .bind(managed_enabled)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 1 {
            sqlx::query("UPDATE managed_project_members SET delivery_claim_state = 'unstarted' WHERE request_id = ?1")
                .bind(request_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn product_creation_delivery_retryable(&self, request_id: &str) -> DbResult<bool> {
        self.product_creation_delivery_retryable_with_managed(request_id, true)
            .await
    }

    pub async fn product_creation_delivery_retryable_with_managed(
        &self,
        request_id: &str,
        managed_enabled: bool,
    ) -> DbResult<bool> {
        let retryable: bool = sqlx::query_scalar(
            "SELECT CASE WHEN j.status = 'delivery_failed'
               AND j.objective_origin <> 'federated_conversation'
               AND NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id AND m.delivery_claim_state = 'ambiguous')
               AND (?2 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id))
               AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = j.request_id)
                    OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id))
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = j.published_conversation_id)
               AND EXISTS (
               SELECT 1 FROM product_conversations product
               WHERE product.id = j.published_product_id
                 AND product.kind = 'ordinary'
                 AND product.ordinary_lifecycle = 'open'
             ) THEN 1 ELSE 0 END
             FROM product_creation_jobs j
             WHERE j.request_id = ?1",
        )
        .bind(request_id)
        .bind(managed_enabled)
        .fetch_one(&self.pool)
        .await?;
        Ok(retryable)
    }

    pub async fn list_product_creation_recovery_jobs(
        &self,
        cursor: Option<(i64, String)>,
    ) -> DbResult<Vec<ProductCreationRecoveryJobRecord>> {
        self.list_product_creation_recovery_jobs_with_managed(cursor, true)
            .await
    }

    pub async fn list_product_creation_recovery_jobs_with_managed(
        &self,
        cursor: Option<(i64, String)>,
        managed_enabled: bool,
    ) -> DbResult<Vec<ProductCreationRecoveryJobRecord>> {
        sqlx::query(
            "SELECT request_id, cwd, objective, objective_origin, objective_slack_request_id, objective_source_instance_id, objective_source_product_conversation_id, objective_source_transcript_id, objective_source_message_id, objective_source_tool_use_id, model, effort, access_plan, workspace, llm_language, status,
                    published_product_id, updated_at_unix_micros, last_error,
                    EXISTS(SELECT 1 FROM project_supplied_preparations s WHERE s.request_id=j.request_id) AS has_supplied_preparation,
                    CASE WHEN j.status = 'delivery_failed' AND j.objective_origin <> 'federated_conversation'
                    AND NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id AND m.delivery_claim_state = 'ambiguous')
               AND (?3 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id))
                    AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = j.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = j.request_id)) AND EXISTS (
                      SELECT 1 FROM product_conversations product
                      WHERE product.id = j.published_product_id
                        AND product.kind = 'ordinary'
                        AND product.ordinary_lifecycle = 'open'
                    ) THEN 1 ELSE 0 END AS delivery_retryable,
                    COALESCE((SELECT json_group_array(json_object('ordinal', ordered.ordinal, 'media_type', ordered.media_type, 'data', ordered.data))
                              FROM (SELECT ordinal, media_type, data FROM product_creation_job_images
                                    WHERE request_id = j.request_id ORDER BY ordinal) ordered), '[]') AS images_json,
                    (SELECT COALESCE(json_group_array(json_object('ordinal', f.ordinal, 'media_type', f.media_type, 'data_sha256', f.data_sha256)), '[]') FROM
                        (SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = j.request_id ORDER BY ordinal) f) AS image_identity_json,
                    EXISTS(SELECT 1 FROM product_creation_retired_images WHERE request_id = j.request_id) AS images_retired
             FROM product_creation_jobs j
             WHERE status IN (
                    'accepted',
                    'claimed',
                    'retry_scheduled',
                    'cancelling',
                    'failed',
                    'cancelled',
                    'delivery_failed',
                    'delivery_pending',
                    'cleanup_ambiguous'
                  )
               AND j.objective_origin <> 'federated_conversation'
               AND (status NOT IN ('delivery_pending', 'delivery_failed') OR EXISTS (
                    SELECT 1 FROM conversations c WHERE c.id = j.published_conversation_id
               ))
               AND (?1 IS NULL OR updated_at_unix_micros < ?1
                    OR (updated_at_unix_micros = ?1 AND request_id < ?2))
             ORDER BY updated_at_unix_micros DESC, request_id DESC
             LIMIT 51",
        )
        .bind(cursor.as_ref().map(|(updated_at, _)| *updated_at))
        .bind(cursor.as_ref().map(|(_, request_id)| request_id))
        .bind(managed_enabled)
        .try_map(|row: SqliteRow| {
            let images_json: String = row.try_get("images_json")?;
            let images = decode_stored_creation_images(&row, &images_json)?;
            let StoredProductCreationImages::Live(images) = images else {
                return Err(sqlx::Error::Decode("retired creation cannot be a recovery job".into()));
            };
            Ok(ProductCreationRecoveryJobRecord {
                request_id: row.try_get("request_id")?,
                status: row.try_get("status")?,
                delivery_retryable: row.try_get("delivery_retryable")?,
                has_supplied_preparation: row.try_get("has_supplied_preparation")?,
                published_product_conversation_id: row.try_get("published_product_id")?,
                intent: ProductCreationIntent {
                    cwd: row.try_get("cwd")?,
                    objective: row.try_get("objective")?,
                    origin: ProductCreationOrigin::from_row(&row)?,
                    model: row.try_get("model")?,
                    access_plan: row.try_get("access_plan")?,
            workspace: workspace_from_row(&row)?,
                    effort: row
                        .try_get::<Option<String>, _>("effort")?
                        .map(|value| {
                            ModelEffort::from_str(&value)
                                .map_err(|error| sqlx::Error::Decode(error.into()))
                        })
                        .transpose()?,
                    llm_language: LlmLanguage::parse_or_default(
                        &row.try_get::<String, _>("llm_language")?,
                    ),
                    images,
                },
                updated_at: unix_micros_to_datetime(row.try_get("updated_at_unix_micros")?)?,
                last_error: row.try_get("last_error")?,
            })
        })
        .fetch_all(&self.pool)
        .await
        .map_err(DbError::from)
    }

    #[allow(clippy::too_many_lines)]
    pub async fn complete_product_creation_delivery(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        steering_fingerprint: &SteeringAcceptanceFingerprint,
        intent: &ProductCreationIntent,
    ) -> DbResult<bool> {
        if !self
            .product_creation_objective_already_durably_accepted(
                request_id,
                Some(steering_fingerprint),
                intent,
            )
            .await?
        {
            return Ok(false);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let published_conversation_id: Option<String> = sqlx::query_scalar(
            "SELECT published_conversation_id
             FROM product_creation_jobs
             WHERE request_id = ?1 AND status = 'delivery_pending'
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = product_creation_jobs.published_conversation_id)
               AND claim_generation = ?2 AND claim_worker_id = ?3 AND claim_token = ?4
               AND claim_lease_until_unix_micros > ?5
               AND provisioning_stage = 'bootstrap_initial_turn'
               AND stage_updated_at_unix_micros <= ?5",
        )
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(published_conversation_id) = published_conversation_id else {
            tx.rollback().await?;
            return Ok(false);
        };
        if !crate::product_admission::admit_product_conversation_operation_tx(
            &mut tx,
            &published_conversation_id,
        )
        .await?
        .is_accepted()
        {
            tx.rollback().await?;
            return Ok(false);
        }
        let project_mapping: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id = ?1)",
        )
        .bind(request_id)
        .fetch_one(&mut *tx)
        .await?;
        if project_mapping {
            let evidence = Self::classify_creation_acceptance_tx(
                &mut tx,
                &published_conversation_id,
                request_id,
            )
            .await?;
            if evidence != CreationAcceptanceEvidence::Exact {
                tx.rollback().await?;
                return Ok(false);
            }
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings b
                 JOIN work_scopes s ON s.id = b.work_scope_id
                 JOIN conversations c ON c.work_scope_id = s.id
                 WHERE b.request_id = ?1 AND c.id = ?2 AND c.archived = 1)",
            )
            .bind(request_id)
            .bind(&published_conversation_id)
            .fetch_one(&mut *tx)
            .await?;
            if !valid {
                tx.rollback().await?;
                return Ok(false);
            }
        } else {
            crate::list_write::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
                .bind(&published_conversation_id)
                .execute(&mut *tx)
                .await?;
        }
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'published', claim_worker_id = NULL, claim_token = NULL,
                 claim_lease_until_unix_micros = NULL, delivery_retry_at_unix_micros = NULL,
                 provisioning_stage = 'finalize_publication', stage_updated_at_unix_micros = ?1,
                 updated_at_unix_micros = MAX(updated_at_unix_micros, ?1)
             WHERE request_id = ?2 AND status = 'delivery_pending'
               AND claim_generation = ?3 AND claim_worker_id = ?4 AND claim_token = ?5
               AND claim_lease_until_unix_micros > ?1
               AND provisioning_stage = 'bootstrap_initial_turn'
               AND stage_updated_at_unix_micros <= ?1",
        )
        .bind(self.product_creation_fence_now())
        .bind(request_id)
        .bind(claim.generation)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn get_product_creation_resource_reservations(
        &self,
        request_id: &str,
    ) -> DbResult<Vec<ProductCreationResourceReservation>> {
        sqlx::query(
            "SELECT id, request_id, generation, repository_identity, resource_identity, status,
                    ownership_token
             FROM product_creation_resource_reservations
             WHERE request_id = ?1
             ORDER BY id",
        )
        .bind(request_id)
        .try_map(|row| parse_product_creation_resource_reservation_row(&row))
        .fetch_all(&self.pool)
        .await
        .map_err(DbError::from)
    }

    pub async fn admit_project_creation_effect(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        effect_token: &str,
    ) -> DbResult<bool> {
        if effect_token.trim().is_empty() {
            return Err(DbError::Serialization(
                "empty Project effect token".to_string(),
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = self.product_creation_fence_now();
        let result = sqlx::query(
            "INSERT INTO product_creation_project_effect_admissions
                (reservation_id, request_id, generation, worker_id, claim_token, effect_token, resource_identity, admitted_at_unix_micros)
             SELECT r.id, r.request_id, r.generation, ?4, ?5, ?6, r.resource_identity, ?7
             FROM product_creation_project_root_starts s
             JOIN product_creation_resource_reservations r ON r.id = s.reservation_id
             JOIN product_creation_jobs j ON j.request_id = s.request_id
             WHERE s.request_id = ?1 AND s.ordinal = ?2 AND r.request_id = ?1
               AND r.status = 'reserved' AND r.ownership_token IS NULL AND r.generation = ?3
               AND j.status = 'claimed' AND j.claim_generation = ?3
               AND j.claim_worker_id = ?4 AND j.claim_token = ?5
               AND j.claim_lease_until_unix_micros > ?7
               AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p
                 WHERE p.request_id = ?1 AND p.checkout_is_root = 1
                   AND NOT (s.ordinal = 0 AND p.destination = r.resource_identity AND p.directory_identity IS NULL
                     AND p.generation = ?3 AND p.worker_id = ?4 AND p.claim_token = ?5))
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?1 OR a.resource_identity = r.resource_identity)
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = ?1 OR u.destination = r.resource_identity)
               AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations other WHERE other.id <> r.id AND other.resource_identity = r.resource_identity AND other.status <> 'released')
             ON CONFLICT DO NOTHING",
        )
        .bind(request_id).bind(ordinal).bind(claim.generation).bind(&claim.worker_id)
        .bind(&claim.token).bind(effect_token).bind(now)
        .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn project_creation_effect_is_live(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        effect_token: &str,
    ) -> DbResult<bool> {
        let live: i64 = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a
             JOIN product_creation_project_root_starts s ON s.reservation_id = a.reservation_id
             JOIN product_creation_resource_reservations r ON r.id = a.reservation_id
             JOIN product_creation_jobs j ON j.request_id = a.request_id
             WHERE s.request_id = ?1 AND s.ordinal = ?2 AND a.request_id = ?1
               AND a.generation = ?3 AND a.worker_id = ?4 AND a.claim_token = ?5 AND a.effect_token = ?6
               AND r.request_id = ?1 AND r.generation = ?3 AND r.status = 'reserved'
               AND r.ownership_token IS NULL AND r.resource_identity = a.resource_identity
               AND j.status = 'claimed' AND j.claim_generation = ?3 AND j.claim_worker_id = ?4
               AND j.claim_token = ?5 AND j.claim_lease_until_unix_micros > ?7)",
        )
        .bind(request_id).bind(ordinal).bind(claim.generation).bind(&claim.worker_id)
        .bind(&claim.token).bind(effect_token).bind(self.product_creation_fence_now())
        .fetch_one(&self.pool).await?;
        Ok(live != 0)
    }

    /// Records a verified physical effect and releases its matching admission atomically.
    /// The caller must own the completed effect and have verified the physical witnesses;
    /// Record a verified effect only after the owner observes completion.
    pub async fn settle_project_creation_effect(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        effect_token: &str,
        evidence: &ProjectCreationPhysicalEvidence<'_>,
    ) -> DbResult<bool> {
        if [
            evidence.ownership_token,
            evidence.checkout_identity,
            evidence.registration_identity,
            evidence.common_identity,
        ]
        .iter()
        .any(|value| value.trim().is_empty())
        {
            return Err(DbError::Serialization(
                "physical evidence must not be empty".to_string(),
            ));
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT r.id, r.status FROM product_creation_project_effect_admissions a
             JOIN product_creation_project_root_starts s ON s.reservation_id = a.reservation_id
             JOIN product_creation_resource_reservations r ON r.id = s.reservation_id
             JOIN product_creation_jobs j ON j.request_id = s.request_id
             WHERE s.request_id = ?1 AND s.ordinal = ?2 AND s.exact_checkout_oid = ?3
               AND a.generation = ?4 AND a.worker_id = ?5 AND a.claim_token = ?6 AND a.effect_token = ?7
               AND ((r.status = 'reserved' AND j.status = 'claimed' AND j.claim_generation = ?4
                     AND j.claim_worker_id = ?5 AND j.claim_token = ?6 AND j.claim_lease_until_unix_micros > ?8)
                    OR (r.status = 'cleanup_required' AND j.status IN ('cancelling', 'deletion_pending')
                        AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = s.request_id)))"
        )
        .bind(request_id).bind(ordinal).bind(evidence.exact_checkout_oid)
        .bind(claim.generation).bind(&claim.worker_id).bind(&claim.token).bind(effect_token)
        .bind(self.product_creation_fence_now())
        .fetch_optional(&mut *tx).await?;
        let Some((reservation_id, status)) = row else {
            tx.rollback().await?;
            return Ok(false);
        };
        let layout: Option<bool> = sqlx::query_scalar(
            "SELECT checkout_is_root FROM project_parent_first_preparations WHERE request_id=?1",
        )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        if layout == Some(true) {
            let updated = sqlx::query("UPDATE project_parent_first_preparations SET directory_identity=?1 WHERE request_id=?2 AND checkout_is_root=1 AND directory_identity IS NULL AND generation=?3 AND worker_id=?4 AND claim_token=?5 AND destination=(SELECT resource_identity FROM product_creation_resource_reservations WHERE id=?6)")
                .bind(evidence.checkout_identity).bind(request_id).bind(claim.generation)
                .bind(&claim.worker_id).bind(&claim.token).bind(&reservation_id)
                .execute(&mut *tx).await?;
            if ordinal != 0 || updated.rows_affected() != 1 {
                tx.rollback().await?;
                return Ok(false);
            }
        }
        sqlx::query("INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES (?1, ?2, ?3, ?4)")
            .bind(&reservation_id).bind(evidence.checkout_identity).bind(evidence.registration_identity).bind(evidence.common_identity)
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE product_creation_resource_reservations SET status = ?1, ownership_token = ?2, updated_at_unix_micros = ?3 WHERE id = ?4")
            .bind(if status == "reserved" { "present" } else { "cleanup_required" })
            .bind(evidence.ownership_token).bind(self.product_creation_fence_now()).bind(&reservation_id)
            .execute(&mut *tx).await?;
        sqlx::query(
            "DELETE FROM product_creation_project_effect_admissions WHERE reservation_id = ?1",
        )
        .bind(&reservation_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn complete_project_creation_no_effect(
        &self,
        request_id: &str,
        ordinal: i64,
        claim: &ProductCreationClaim,
        effect_token: &str,
    ) -> DbResult<bool> {
        let result = sqlx::query(
            "DELETE FROM product_creation_project_effect_admissions
             WHERE request_id = ?1 AND generation = ?3 AND worker_id = ?4
               AND claim_token = ?5 AND effect_token = ?6
               AND reservation_id = (SELECT reservation_id FROM product_creation_project_root_starts WHERE request_id = ?1 AND ordinal = ?2)",
        ).bind(request_id).bind(ordinal).bind(claim.generation).bind(&claim.worker_id)
         .bind(&claim.token).bind(effect_token).execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn reserve_product_creation_resource(
        &self,
        reservation_id: &str,
        request_id: &str,
        claim: &ProductCreationClaim,
        repository_identity: &str,
        resource_identity: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let (mut tx, custody) = input_custody::reservation_preflight(&self.pool, |snapshot| {
            snapshot
                .parent_first_target_conflicts(request_id, std::path::Path::new(resource_identity))
        })
        .await?;
        if custody.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "resource destination conflicts with parent-first workspace custody".into(),
            ));
        }
        let inserted = sqlx::query(
            "INSERT INTO product_creation_resource_reservations (
                id, request_id, generation, repository_identity, resource_identity,
                status, created_at_unix_micros, updated_at_unix_micros
             ) SELECT ?1, ?2, ?3, ?4, ?5, 'reserved', ?6, ?6
               WHERE EXISTS (
                   SELECT 1 FROM product_creation_jobs j
                   WHERE j.request_id = ?2 AND j.status = 'claimed'
                     AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = j.request_id OR u.destination = ?5)
                     AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?2 OR a.resource_identity = ?5)
                     AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = ?2 OR r.resource_identity = ?5)
                     AND j.claim_generation = ?3 AND j.claim_worker_id = ?7 AND j.claim_token = ?8
                     AND j.claim_lease_until_unix_micros > ?9
                     AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL
               )
             ON CONFLICT(request_id, resource_identity) DO UPDATE SET
                generation = excluded.generation,
                repository_identity = excluded.repository_identity,
                status = CASE
                    WHEN product_creation_resource_reservations.status = 'present'
                        THEN 'present'
                    ELSE 'reserved'
                END,
                updated_at_unix_micros = excluded.updated_at_unix_micros",
        )
        .bind(reservation_id)
        .bind(request_id)
        .bind(claim.generation)
        .bind(repository_identity)
        .bind(resource_identity)
        .bind(datetime_to_unix_micros(now))
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(self.product_creation_fence_now().max(datetime_to_unix_micros(now)))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(inserted.rows_affected() == 1)
    }

    pub async fn record_product_creation_resource_ownership(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        resource_identity: &str,
        ownership_token: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        if ownership_token.trim().is_empty() {
            return Err(DbError::Serialization(
                "product creation ownership token must not be empty".to_string(),
            ));
        }
        let updated = sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET ownership_token = ?7, updated_at_unix_micros = ?1
             WHERE request_id = ?2 AND generation = ?3 AND resource_identity = ?4
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?2)
               AND (
                   (status = 'reserved' AND (ownership_token IS NULL OR ownership_token = ?7))
                   OR (status = 'present' AND ownership_token = ?7)
               )
               AND EXISTS (
                   SELECT 1 FROM product_creation_jobs j
                   WHERE j.request_id = ?2 AND j.status = 'claimed'
                     AND j.claim_generation = ?3 AND j.claim_worker_id = ?5 AND j.claim_token = ?6
                     AND j.claim_lease_until_unix_micros > ?1
               )",
        )
        .bind(datetime_to_unix_micros(now))
        .bind(request_id)
        .bind(claim.generation)
        .bind(resource_identity)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(ownership_token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn record_product_creation_worktree_identity(
        &self,
        reservation_id: &str,
        claim: &ProductCreationClaim,
        identity: &crate::project_root_observation::CheckoutIdentity,
    ) -> DbResult<bool> {
        let result = sqlx::query(
            "INSERT INTO product_creation_worktree_identities (reservation_id, checkout_identity, git_dir_identity, common_dir_identity)
             SELECT r.id, ?5, ?6, ?7 FROM product_creation_resource_reservations r
             JOIN product_creation_jobs j ON j.request_id = r.request_id
             WHERE r.id = ?1 AND r.generation = ?2 AND r.status = 'reserved'
               AND j.status = 'claimed' AND j.claim_generation = ?2 AND j.claim_worker_id = ?3 AND j.claim_token = ?4
               AND j.claim_lease_until_unix_micros > ?8
             ON CONFLICT DO NOTHING",
        ).bind(reservation_id).bind(claim.generation).bind(&claim.worker_id).bind(&claim.token)
         .bind(&identity.checkout).bind(&identity.git_dir).bind(&identity.common_dir)
         .bind(self.product_creation_fence_now()).execute(&self.pool).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn product_creation_worktree_identity(
        &self,
        reservation_id: &str,
    ) -> DbResult<Option<crate::project_root_observation::CheckoutIdentity>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_worktree_identities WHERE reservation_id = ?1",
        ).bind(reservation_id).fetch_optional(&self.pool).await?;
        Ok(row.map(|(checkout, git_dir, common_dir)| {
            crate::project_root_observation::CheckoutIdentity {
                checkout,
                git_dir,
                common_dir,
            }
        }))
    }

    pub async fn mark_product_creation_resource_present(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        resource_identity: &str,
        ownership_token: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        if ownership_token.trim().is_empty() {
            return Err(DbError::Serialization(
                "product creation ownership token must not be empty".to_string(),
            ));
        }
        let updated = sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET status = 'present', ownership_token = ?7, updated_at_unix_micros = ?1
             WHERE request_id = ?2 AND generation = ?3 AND resource_identity = ?4
               AND status = 'reserved'
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?2)
               AND EXISTS (
                   SELECT 1 FROM product_creation_jobs j
                   WHERE j.request_id = ?2 AND j.status = 'claimed'
                     AND j.claim_generation = ?3 AND j.claim_worker_id = ?5 AND j.claim_token = ?6
                     AND j.claim_lease_until_unix_micros > ?1
                     AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL
               )",
        )
        .bind(datetime_to_unix_micros(now))
        .bind(request_id)
        .bind(claim.generation)
        .bind(resource_identity)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .bind(ownership_token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn reset_product_creation_resource_after_cleanup(
        &self,
        request_id: &str,
        claim: &ProductCreationClaim,
        resource_identity: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let updated = sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET status = 'reserved', ownership_token = NULL, updated_at_unix_micros = ?1
             WHERE request_id = ?2 AND generation = ?3 AND resource_identity = ?4
               AND status IN ('reserved', 'present')
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?2)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e WHERE e.reservation_id = product_creation_resource_reservations.id)
               AND EXISTS (
                   SELECT 1 FROM product_creation_jobs job
                   WHERE job.request_id = ?2 AND job.status = 'claimed'
                     AND job.claim_generation = ?3 AND job.claim_worker_id = ?5
                     AND job.claim_token = ?6 AND job.claim_lease_until_unix_micros > ?1
               )",
        )
        .bind(datetime_to_unix_micros(now))
        .bind(request_id)
        .bind(claim.generation)
        .bind(resource_identity)
        .bind(&claim.worker_id)
        .bind(&claim.token)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn mark_product_creation_resource_cleanup_conflict(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation_id: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        self.reconcile_product_creation_resource_cleanup(
            cleanup,
            reservation_id,
            ProductCreationResourceCleanupDisposition::Conflict,
            now,
        )
        .await
    }

    pub async fn release_product_creation_resource(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation_id: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        self.reconcile_product_creation_resource_cleanup(
            cleanup,
            reservation_id,
            ProductCreationResourceCleanupDisposition::Released,
            now,
        )
        .await
    }

    pub async fn cancel_product_creation(
        &self,
        request_id: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let now_micros = datetime_to_unix_micros(now);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let generation: Option<i64> = crate::list_write::query_scalar(
            "UPDATE product_creation_jobs
             SET status = 'cancelling', claim_generation = claim_generation + 1,
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL,
                 retry_at_unix_micros = NULL,
                 cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL,
                 last_error = NULL, cancelled_at_unix_micros = NULL,
                 published_product_id = NULL, published_conversation_id = NULL,
                 deletion_requested_at_unix_micros = NULL, updated_at_unix_micros = ?2
             WHERE request_id = ?1
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND objective_origin <> 'federated_conversation'
               AND (status IN ('accepted', 'claimed', 'retry_scheduled')
                    OR (status = 'delivery_pending' AND EXISTS (
                        SELECT 1 FROM conversations c
                        JOIN product_conversations p ON p.id = c.product_conversation_id
                        WHERE c.id = product_creation_jobs.published_conversation_id
                          AND p.id = product_creation_jobs.product_conversation_id
                          AND p.id = product_creation_jobs.published_product_id
                          AND p.kind = 'ordinary' AND p.ordinary_lifecycle = 'open'
                          AND c.archived = 1 AND c.runtime_role = 'user'
                          AND c.parent_conversation_id IS NULL
                          AND NOT EXISTS (SELECT 1 FROM conversations other
                              WHERE other.product_conversation_id = p.id AND other.id <> c.id)
                          AND NOT EXISTS (SELECT 1 FROM steering_acceptance_receipts receipt
                              WHERE receipt.conversation_id = c.id))))
             RETURNING claim_generation",
        )
        .bind(request_id)
        .bind(now_micros)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(generation) = generation else {
            return Ok(false);
        };
        sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET generation = ?3, status = 'cleanup_required', updated_at_unix_micros = ?2
             WHERE request_id = ?1 AND status IN ('reserved', 'present', 'cleanup_required')",
        )
        .bind(request_id)
        .bind(now_micros)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
        crate::list_write::query(
            "UPDATE product_creation_jobs SET status = 'cleanup_ambiguous', last_error = 'parent-first checkout effect admitted; manual custody review required' WHERE request_id = ?1 AND status = 'cancelling' AND EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = product_creation_jobs.request_id) AND EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        crate::list_write::query(
            "UPDATE product_creation_jobs SET status = 'cleanup_ambiguous', last_error = 'supplied Project preparation retained; manual custody review required' WHERE request_id = ?1 AND status = 'cancelling' AND EXISTS (SELECT 1 FROM project_supplied_preparations s WHERE s.request_id = product_creation_jobs.request_id)",
        )
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn request_product_creation_deletion(
        &self,
        request_id: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let now_micros = datetime_to_unix_micros(now);
        let mut tx = self.pool.begin().await?;
        let job: Option<i64> = sqlx::query_scalar(
            "SELECT claim_generation FROM product_creation_jobs
             WHERE request_id = ?1
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_supplied_preparations s WHERE s.request_id = product_creation_jobs.request_id)
               AND objective_origin <> 'federated_conversation'
               AND status IN ('accepted', 'claimed', 'retry_scheduled', 'cancelling', 'cancelled', 'failed', 'cleanup_ambiguous')
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)
               AND published_product_id IS NULL AND published_conversation_id IS NULL",
        )
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(generation) = job else {
            tx.rollback().await?;
            return Ok(false);
        };
        let updated = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'deletion_pending', claim_generation = claim_generation + 1,
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL,
                 retry_at_unix_micros = NULL,
                 cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL,
                 last_error = NULL, cancelled_at_unix_micros = NULL,
                 deletion_requested_at_unix_micros = ?2, updated_at_unix_micros = ?2
             WHERE request_id = ?1 AND claim_generation = ?3
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_supplied_preparations s WHERE s.request_id = product_creation_jobs.request_id)
               AND objective_origin <> 'federated_conversation'
               AND status IN ('accepted', 'claimed', 'retry_scheduled', 'cancelling', 'cancelled', 'failed', 'cleanup_ambiguous')
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)
               AND published_product_id IS NULL AND published_conversation_id IS NULL",
        )
        .bind(request_id)
        .bind(now_micros)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET generation = ?3, status = 'cleanup_required', updated_at_unix_micros = ?2
             WHERE request_id = ?1 AND status IN ('reserved', 'present', 'cleanup_required', 'conflict')",
        )
        .bind(request_id)
        .bind(now_micros)
        .bind(generation + 1)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn claim_next_product_creation_cleanup(
        &self,
        worker_id: &str,
        token: &str,
        now: DateTime<Utc>,
        lease_duration: chrono::Duration,
    ) -> DbResult<Option<ProductCreationCleanupJob>> {
        let now_micros = datetime_to_unix_micros(now);
        let lease_until = now + lease_duration;
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT request_id, product_conversation_id, cwd, objective, objective_origin, objective_slack_request_id, objective_source_instance_id, objective_source_product_conversation_id, objective_source_transcript_id, objective_source_message_id, objective_source_tool_use_id, model, effort, access_plan, workspace, llm_language, status,
                    provisioning_stage, stage_updated_at_unix_micros,
                    accepted_at_unix_micros, updated_at_unix_micros, attempt_count,
                    claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros,
                    retry_at_unix_micros, cleanup_worker_id, cleanup_token, cleanup_lease_until_unix_micros,
                    delivery_attempt_count, delivery_retry_at_unix_micros,
                    pin_exact_checkout_oid, pin_logical_base, pin_freshness,
                    staging_path, staging_repo_root, staging_exact_oid,
                    published_product_id, published_conversation_id, last_error,
                    cancelled_at_unix_micros, deletion_requested_at_unix_micros,
                    COALESCE((SELECT json_group_array(json_object('ordinal', i.ordinal, 'media_type', i.media_type, 'data', i.data))
                              FROM (SELECT ordinal, media_type, data FROM product_creation_job_images
                                    WHERE request_id = j.request_id ORDER BY ordinal) i), '[]') AS images_json,
                    (SELECT COALESCE(json_group_array(json_object('ordinal', f.ordinal, 'media_type', f.media_type, 'data_sha256', f.data_sha256)), '[]') FROM
                        (SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = j.request_id ORDER BY ordinal) f) AS image_identity_json,
                    EXISTS(SELECT 1 FROM product_creation_retired_images WHERE request_id = j.request_id) AS images_retired
             FROM product_creation_jobs j
             WHERE updated_at_unix_micros <= ?1
               AND (cleanup_lease_until_unix_micros IS NULL OR cleanup_lease_until_unix_micros <= ?1)
               AND status IN ('cancelling', 'deletion_pending')
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = j.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = j.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_supplied_preparations s WHERE s.request_id = j.request_id)
               AND (EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = j.request_id)
                    OR NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = j.request_id))
             ORDER BY updated_at_unix_micros, request_id
             LIMIT 1",
        )
        .bind(now_micros)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(None);
        };
        let request_id: String = row.try_get("request_id")?;
        let generation: i64 = row.try_get("claim_generation")?;
        let claimed = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET cleanup_worker_id = ?1, cleanup_token = ?2,
                 cleanup_lease_until_unix_micros = ?3
             WHERE request_id = ?4 AND claim_generation = ?5
               AND (cleanup_lease_until_unix_micros IS NULL OR cleanup_lease_until_unix_micros <= ?6)
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)",
        )
        .bind(worker_id)
        .bind(token)
        .bind(datetime_to_unix_micros(lease_until))
        .bind(&request_id)
        .bind(generation)
        .bind(now_micros)
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(None);
        }
        tx.commit().await?;
        let mut job = self
            .load_product_creation_job(&request_id)
            .await?
            .ok_or_else(|| {
                DbError::Serialization("claimed product cleanup job missing".to_string())
            })?;
        job.claim_generation = generation;
        let reservations = self
            .get_product_creation_resource_reservations(&request_id)
            .await?;
        Ok(Some(ProductCreationCleanupJob {
            job,
            claim: ProductCreationCleanupClaim {
                worker_id: worker_id.to_string(),
                token: token.to_string(),
                generation,
                lease_until,
            },
            reservations,
        }))
    }

    pub async fn mark_claimed_product_creation_cleanup_ambiguous(
        &self,
        cleanup: &ProductCreationCleanupJob,
        cleanup_error: &str,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let result = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET status = 'cleanup_ambiguous', retry_at_unix_micros = NULL,
                 deletion_requested_at_unix_micros = NULL,
                 cleanup_worker_id = NULL, cleanup_token = NULL,
                 cleanup_lease_until_unix_micros = NULL,
                 last_error = ?1, updated_at_unix_micros = ?2
             WHERE request_id = ?3 AND claim_generation = ?4
               AND status IN ('cancelling', 'deletion_pending')
               AND cleanup_worker_id = ?5 AND cleanup_token = ?6
               AND cleanup_lease_until_unix_micros > ?2
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)",
        )
        .bind(cleanup_error)
        .bind(datetime_to_unix_micros(now))
        .bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn schedule_product_creation_cleanup_retry(
        &self,
        cleanup: &ProductCreationCleanupJob,
        next_attempt_at: DateTime<Utc>,
    ) -> DbResult<bool> {
        let result = crate::list_write::query(
            "UPDATE product_creation_jobs
             SET updated_at_unix_micros = ?1,
                 cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL
             WHERE request_id = ?2 AND claim_generation = ?3
               AND status IN ('cancelling', 'deletion_pending')
               AND cleanup_worker_id = ?4 AND cleanup_token = ?5
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)",
        )
        .bind(datetime_to_unix_micros(next_attempt_at))
        .bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn admit_legacy_creation_cleanup(
        &self,
        cleanup: &crate::CreationCleanupJob,
        reservation_id: &str,
        repository: &str,
        resource: &str,
        effect_token: &str,
    ) -> DbResult<bool> {
        let (mut tx, referenced) =
            input_custody::custody_preflight(&self.pool, |references, reservations| {
                let target = std::path::Path::new(resource);
                Ok(references.conflicts("", target)?
                    || reservations.parent_first_target_conflicts("", target)?)
            })
            .await?;
        if referenced.map_err(DbError::Serialization)? {
            return Err(DbError::Serialization(
                "legacy creation cleanup target has active references or parent-first custody"
                    .into(),
            ));
        }
        let generation = i64::try_from(cleanup.generation)
            .map_err(|_| DbError::Serialization("invalid cleanup generation".into()))?;
        let inserted = sqlx::query(
            "UPDATE conversation_creation_resource_reservations AS r
             SET cleanup_effect_token = ?9, cleanup_effect_diagnostic = 'Cleanup effect admitted; if interrupted or failed, inspect ownership and effect outcome before manual recovery'
             WHERE r.id = ?1 AND r.job_id = ?2 AND r.generation = ?3 AND r.resource_identity = ?4
               AND r.status = 'cleanup_required' AND r.repository_identity = ?10 AND r.cleanup_effect_token IS NULL
               AND EXISTS (SELECT 1 FROM conversation_creation_jobs j WHERE j.id = r.job_id AND j.generation = ?3 AND j.status = ?5 AND j.cleanup_worker_id = ?6 AND j.cleanup_token = ?7 AND j.cleanup_lease_until > ?8)
               AND NOT EXISTS (SELECT 1 FROM conversation_creation_resource_reservations a WHERE a.cleanup_effect_token IS NOT NULL AND (a.job_id = r.job_id OR a.resource_identity = r.resource_identity))"
        ).bind(reservation_id).bind(&cleanup.job_id).bind(generation).bind(resource)
            .bind(&cleanup.status).bind(&cleanup.worker_id).bind(&cleanup.token)
            .bind(phoenix_time::utc_now().to_rfc3339()).bind(effect_token).bind(repository).execute(&mut *tx).await?;
        let admitted = inserted.rows_affected() == 1;
        tx.commit().await?;
        Ok(admitted)
    }

    pub async fn settle_legacy_creation_cleanup(
        &self,
        cleanup: &crate::CreationCleanupJob,
        reservation_id: &str,
        effect_token: &str,
    ) -> DbResult<bool> {
        let generation = i64::try_from(cleanup.generation)
            .map_err(|_| DbError::Serialization("invalid cleanup generation".into()))?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let released = sqlx::query(
            "UPDATE conversation_creation_resource_reservations AS r
             SET status = 'released', updated_at = ?7, cleanup_effect_token = NULL, cleanup_effect_diagnostic = NULL
             WHERE r.id = ?1 AND r.job_id = ?2 AND r.generation = ?3 AND r.status = 'cleanup_required' AND r.cleanup_effect_token = ?6
               AND EXISTS (SELECT 1 FROM conversation_creation_jobs j WHERE j.id = r.job_id AND j.generation = ?3 AND j.cleanup_worker_id = ?4 AND j.cleanup_token = ?5)"
        ).bind(reservation_id).bind(&cleanup.job_id).bind(generation).bind(&cleanup.worker_id)
            .bind(&cleanup.token).bind(effect_token).bind(phoenix_time::utc_now().to_rfc3339())
            .execute(&mut *tx).await?;
        if released.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn admit_product_creation_cleanup_effect(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation: &ProductCreationResourceReservation,
        effect_token: &str,
    ) -> DbResult<bool> {
        if effect_token.is_empty() {
            return Err(DbError::Serialization("empty cleanup effect token".into()));
        }
        let (mut tx, referenced) =
            input_custody::custody_preflight(&self.pool, |references, reservations| {
                let target = std::path::Path::new(&reservation.resource_identity);
                Ok(references.conflicts(&cleanup.job.request_id, target)?
                    || reservations
                        .parent_first_target_conflicts(&cleanup.job.request_id, target)?)
            })
            .await?;
        let referenced = referenced.map_err(DbError::Serialization)?;
        if referenced {
            tx.rollback().await?;
            return Ok(false);
        }
        let now = self.product_creation_fence_now();
        let result = sqlx::query(
            "INSERT INTO product_creation_project_effect_admissions
                (reservation_id, request_id, generation, worker_id, claim_token, effect_token, resource_identity, admitted_at_unix_micros)
             SELECT r.id, r.request_id, r.generation, ?4, ?5, ?6, r.resource_identity, ?7
             FROM product_creation_resource_reservations r JOIN product_creation_jobs j ON j.request_id = r.request_id
             WHERE r.id = ?1 AND r.request_id = ?2 AND r.generation = ?3
               AND r.repository_identity = ?8 AND r.resource_identity = ?9
               AND r.ownership_token IS ?10 AND r.status = ?11
               AND r.status IN ('cleanup_required', 'conflict')
               AND j.status IN ('cancelling', 'deletion_pending') AND j.claim_generation = ?3
               AND j.cleanup_worker_id = ?4 AND j.cleanup_token = ?5 AND j.cleanup_lease_until_unix_micros > ?7
               AND j.published_product_id IS NULL AND j.published_conversation_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?2 OR a.resource_identity = r.resource_identity)
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = ?2 OR u.destination = r.resource_identity)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations other ON other.id = e.reservation_id WHERE other.request_id = ?2)
               AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = ?2)
               AND NOT EXISTS (SELECT 1 FROM product_creation_resource_reservations other WHERE other.id <> r.id AND other.resource_identity = r.resource_identity AND other.status <> 'released')
             ON CONFLICT DO NOTHING",
        )
        .bind(&reservation.id).bind(&cleanup.job.request_id).bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id).bind(&cleanup.claim.token).bind(effect_token).bind(now)
        .bind(&reservation.repository_identity).bind(&reservation.resource_identity)
        .bind(&reservation.ownership_token).bind(&reservation.status)
        .execute(&mut *tx).await?;
        if result.rows_affected() == 1 {
            sqlx::query("INSERT INTO product_creation_cleanup_evidence
                (reservation_id, repository_identity, resource_identity, ownership_token,
                 source_root, source_checkout, source_git_dir, source_common_dir,
                 target_checkout, target_git_dir, target_common_dir)
                SELECT r.id, r.repository_identity, r.resource_identity, r.ownership_token,
                       s.source_root, s.checkout_identity, s.git_dir_identity, s.common_dir_identity,
                       t.checkout_identity, t.git_dir_identity, t.common_dir_identity
                FROM product_creation_resource_reservations r
                LEFT JOIN product_creation_source_identities s ON s.request_id = r.request_id
                LEFT JOIN product_creation_worktree_identities t ON t.reservation_id = r.id
                WHERE r.id = ?1")
                .bind(&reservation.id).execute(&mut *tx).await?;
            crate::list_write::query("UPDATE product_creation_jobs SET last_error = 'Cleanup effect admitted; if interrupted, inspect the reservation and filesystem before manual recovery' WHERE request_id = ?1")
                .bind(&cleanup.job.request_id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn admitted_product_creation_cleanup_evidence(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation: &ProductCreationResourceReservation,
        effect_token: &str,
    ) -> DbResult<Option<ProductCreationAdmittedCleanupEvidence>> {
        let row = sqlx::query(
            "SELECT e.source_root, e.source_checkout, e.source_git_dir, e.source_common_dir,
                    e.target_checkout, e.target_git_dir, e.target_common_dir
             FROM product_creation_project_effect_admissions a
             JOIN product_creation_cleanup_evidence e ON e.reservation_id = a.reservation_id
             WHERE a.reservation_id = ?1 AND a.request_id = ?2 AND a.generation = ?3
               AND a.worker_id = ?4 AND a.claim_token = ?5 AND a.effect_token = ?6",
        )
        .bind(&reservation.id)
        .bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(effect_token)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let source = match (
            row.try_get::<Option<String>, _>(0)?,
            row.try_get::<Option<String>, _>(1)?,
            row.try_get::<Option<String>, _>(2)?,
            row.try_get::<Option<String>, _>(3)?,
        ) {
            (Some(root), Some(checkout), Some(git_dir), Some(common_dir)) => Some((
                root,
                crate::project_root_observation::CheckoutIdentity {
                    checkout,
                    git_dir,
                    common_dir,
                },
            )),
            (None, None, None, None) => None,
            _ => {
                return Err(DbError::Serialization(
                    "incomplete admitted source identity".into(),
                ));
            }
        };
        let target = match (
            row.try_get::<Option<String>, _>(4)?,
            row.try_get::<Option<String>, _>(5)?,
            row.try_get::<Option<String>, _>(6)?,
        ) {
            (Some(checkout), Some(git_dir), Some(common_dir)) => {
                Some(crate::project_root_observation::CheckoutIdentity {
                    checkout,
                    git_dir,
                    common_dir,
                })
            }
            (None, None, None) => None,
            _ => {
                return Err(DbError::Serialization(
                    "incomplete admitted target identity".into(),
                ));
            }
        };
        Ok(Some(ProductCreationAdmittedCleanupEvidence {
            source,
            target,
        }))
    }

    pub async fn mark_admitted_product_creation_cleanup_ambiguous(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation: &ProductCreationResourceReservation,
        effect_token: &str,
        reason: &str,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = crate::list_write::query(
            "UPDATE product_creation_jobs SET status = 'cleanup_ambiguous', last_error = ?1,
                deletion_requested_at_unix_micros = NULL,
                cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL,
                updated_at_unix_micros = ?2
             WHERE request_id = ?3 AND claim_generation = ?4 AND cleanup_worker_id = ?5 AND cleanup_token = ?6
               AND status IN ('cancelling', 'deletion_pending')
               AND EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a
                   WHERE a.reservation_id = ?7 AND a.request_id = ?3 AND a.generation = ?4
                     AND a.worker_id = ?5 AND a.claim_token = ?6 AND a.effect_token = ?8)",
        ).bind(reason).bind(self.product_creation_fence_now()).bind(&cleanup.job.request_id)
         .bind(cleanup.claim.generation).bind(&cleanup.claim.worker_id).bind(&cleanup.claim.token)
         .bind(&reservation.id).bind(effect_token).execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn settle_product_creation_cleanup_effect(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation: &ProductCreationResourceReservation,
        effect_token: &str,
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = sqlx::query(
            "UPDATE product_creation_resource_reservations SET status = 'released', updated_at_unix_micros = ?1
             WHERE id = ?2 AND request_id = ?3 AND generation = ?4 AND status = ?5
               AND repository_identity = ?6 AND resource_identity = ?7 AND ownership_token IS ?8
               AND EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a
                   JOIN product_creation_cleanup_evidence e ON e.reservation_id = a.reservation_id
                   LEFT JOIN product_creation_source_identities s ON s.request_id = a.request_id
                   LEFT JOIN product_creation_worktree_identities t ON t.reservation_id = a.reservation_id
                   WHERE a.reservation_id = ?2 AND a.request_id = ?3 AND a.generation = ?4
                     AND a.worker_id = ?9 AND a.claim_token = ?10 AND a.effect_token = ?11
                     AND a.resource_identity = product_creation_resource_reservations.resource_identity
                     AND e.repository_identity = product_creation_resource_reservations.repository_identity
                     AND e.resource_identity = product_creation_resource_reservations.resource_identity
                     AND e.ownership_token IS product_creation_resource_reservations.ownership_token
                     AND e.source_root IS s.source_root AND e.source_checkout IS s.checkout_identity
                     AND e.source_git_dir IS s.git_dir_identity AND e.source_common_dir IS s.common_dir_identity
                     AND e.target_checkout IS t.checkout_identity AND e.target_git_dir IS t.git_dir_identity
                     AND e.target_common_dir IS t.common_dir_identity)",
        )
        .bind(self.product_creation_fence_now()).bind(&reservation.id).bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation).bind(&reservation.status).bind(&reservation.repository_identity)
        .bind(&reservation.resource_identity).bind(&reservation.ownership_token)
        .bind(&cleanup.claim.worker_id).bind(&cleanup.claim.token).bind(effect_token)
        .execute(&mut *tx).await?;
        if result.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        sqlx::query("DELETE FROM product_creation_project_effect_admissions WHERE reservation_id = ?1 AND effect_token = ?2")
            .bind(&reservation.id).bind(effect_token).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn reconcile_product_creation_resource_cleanup(
        &self,
        cleanup: &ProductCreationCleanupJob,
        reservation_id: &str,
        disposition: ProductCreationResourceCleanupDisposition,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let status = match disposition {
            ProductCreationResourceCleanupDisposition::Released => "released",
            ProductCreationResourceCleanupDisposition::Conflict => "conflict",
        };
        let result = sqlx::query(
            "UPDATE product_creation_resource_reservations
             SET status = ?7, updated_at_unix_micros = ?1
             WHERE id = ?2 AND request_id = ?3 AND generation = ?4
               AND (status = 'cleanup_required' OR status = 'conflict')
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = ?3)
               AND (?7 <> 'released' OR (
                   NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = ?3)
                   AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e WHERE e.reservation_id = ?2)))
               AND EXISTS (
                   SELECT 1 FROM product_creation_jobs j
                   WHERE j.request_id = ?3 AND j.claim_generation = ?4
                     AND j.cleanup_worker_id = ?5 AND j.cleanup_token = ?6
                     AND j.cleanup_lease_until_unix_micros > ?1
               )",
        )
        .bind(datetime_to_unix_micros(now))
        .bind(reservation_id)
        .bind(&cleanup.job.request_id)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(status)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    #[allow(clippy::too_many_lines)]
    pub async fn finish_product_creation_cleanup(
        &self,
        cleanup: &ProductCreationCleanupJob,
        now: DateTime<Utc>,
    ) -> DbResult<bool> {
        let now_micros = datetime_to_unix_micros(now);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let authoritative: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT product_conversation_id, published_product_id, published_conversation_id
             FROM product_creation_jobs
             WHERE request_id = ?1 AND status = ?2 AND claim_generation = ?3
               AND cleanup_worker_id = ?4 AND cleanup_token = ?5
               AND cleanup_lease_until_unix_micros > ?6
               AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM project_supplied_preparations s WHERE s.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id)",
        )
        .bind(&cleanup.job.request_id)
        .bind(&cleanup.job.status)
        .bind(cleanup.claim.generation)
        .bind(&cleanup.claim.worker_id)
        .bind(&cleanup.claim.token)
        .bind(now_micros)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((reserved_id, product_id, conversation_id)) = authoritative else {
            return Ok(false);
        };
        if reserved_id != cleanup.job.product_conversation_id.as_str()
            || product_id.as_deref()
                != cleanup
                    .job
                    .published_product_id
                    .as_ref()
                    .map(ProductConversationId::as_str)
            || conversation_id != cleanup.job.published_conversation_id
        {
            return Err(DbError::Serialization(
                "product creation cleanup identity mismatch".to_string(),
            ));
        }
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_resource_reservations
             WHERE request_id = ?1 AND status != 'released'",
        )
        .bind(&cleanup.job.request_id)
        .fetch_one(&mut *tx)
        .await?;
        if remaining != 0 {
            tx.rollback().await?;
            return Err(DbError::Serialization(
                "product creation cleanup still has unreconciled resources".to_string(),
            ));
        }
        if product_id.is_some() || conversation_id.is_some() {
            return Err(DbError::Serialization(
                "product creation cleanup retained published identity".to_string(),
            ));
        }
        let staged_product_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_conversations WHERE id = ?1)")
                .bind(&reserved_id)
                .fetch_one(&mut *tx)
                .await?;
        if staged_product_exists {
            let aggregate: Option<(String, String)> = sqlx::query_as(
                "SELECT c.id, c.work_scope_id FROM conversations c
                 JOIN product_conversations p ON p.id = c.product_conversation_id
                 JOIN product_conversation_work_scopes attachment
                   ON attachment.product_conversation_id = p.id
                  AND attachment.work_scope_id = c.work_scope_id
                 WHERE p.id = ?1 AND p.kind = 'ordinary'
                   AND p.ordinary_lifecycle = 'open' AND c.archived = 1
                   AND c.runtime_role = 'user' AND c.parent_conversation_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM conversations other
                       WHERE other.id <> c.id AND (other.product_conversation_id = p.id
                           OR other.work_scope_id = c.work_scope_id
                           OR other.parent_conversation_id = c.id))
                   AND NOT EXISTS (SELECT 1 FROM product_conversation_work_scopes other_attachment
                       WHERE other_attachment.product_conversation_id = p.id
                         AND other_attachment.work_scope_id <> c.work_scope_id)
                   AND NOT EXISTS (SELECT 1 FROM product_conversation_work_scopes other_owner
                       WHERE other_owner.work_scope_id = c.work_scope_id
                         AND other_owner.product_conversation_id <> p.id)
                   AND NOT EXISTS (SELECT 1 FROM steering_acceptance_receipts receipt
                       WHERE receipt.conversation_id = c.id)",
            )
            .bind(&reserved_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((conversation_id, scope_id)) = aggregate else {
                return Err(DbError::Serialization(
                    "product creation cleanup staged aggregate mismatch or accepted input"
                        .to_string(),
                ));
            };
            let deleted = Self::hard_delete_conversation_tx(
                &mut tx,
                &conversation_id,
                sqlite_telemetry::ParentSqliteObserver::UninstrumentedNested,
                None,
            )
            .await?;
            if deleted != (true, true) {
                return Err(DbError::Serialization(
                    "staged aggregate was not deleted".to_string(),
                ));
            }
            Self::delete_work_scope_if_empty(&mut tx, &scope_id).await?;
            let scope_remains: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM work_scopes WHERE id = ?1)")
                    .bind(&scope_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if scope_remains {
                return Err(DbError::Serialization(
                    "staged work scope was not deleted".to_string(),
                ));
            }
        }
        match cleanup.job.status.as_str() {
            "cancelling" => {
                let updated = crate::list_write::query(
                    "UPDATE product_creation_jobs
                     SET status = 'cancelled', cancelled_at_unix_micros = ?1,
                         updated_at_unix_micros = ?1,
                         cleanup_worker_id = NULL, cleanup_token = NULL,
                         cleanup_lease_until_unix_micros = NULL
                     WHERE request_id = ?2 AND status = 'cancelling' AND claim_generation = ?3
                       AND cleanup_worker_id = ?4 AND cleanup_token = ?5
                       AND cleanup_lease_until_unix_micros > ?1",
                )
                .bind(now_micros)
                .bind(&cleanup.job.request_id)
                .bind(cleanup.claim.generation)
                .bind(&cleanup.claim.worker_id)
                .bind(&cleanup.claim.token)
                .execute(&mut *tx)
                .await?;
                if updated.rows_affected() != 1 {
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            "deletion_pending" => {
                let deleted = crate::list_write::query(
                    "DELETE FROM product_creation_jobs
                     WHERE request_id = ?1 AND status = 'deletion_pending' AND claim_generation = ?2
                       AND cleanup_worker_id = ?3 AND cleanup_token = ?4
                       AND cleanup_lease_until_unix_micros > ?5",
                )
                .bind(&cleanup.job.request_id)
                .bind(cleanup.claim.generation)
                .bind(&cleanup.claim.worker_id)
                .bind(&cleanup.claim.token)
                .bind(now_micros)
                .execute(&mut *tx)
                .await?;
                if deleted.rows_affected() != 1 {
                    tx.rollback().await?;
                    return Ok(false);
                }
            }
            other => {
                tx.rollback().await?;
                return Err(DbError::Serialization(format!(
                    "unexpected product creation cleanup status: {other}"
                )));
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn next_product_creation_deadline(&self) -> DbResult<Option<DateTime<Utc>>> {
        self.next_product_creation_deadline_with_managed(true).await
    }

    pub async fn next_product_creation_deadline_with_managed(
        &self,
        managed_enabled: bool,
    ) -> DbResult<Option<DateTime<Utc>>> {
        let deadline: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(deadline) FROM (
                 SELECT accepted_at_unix_micros AS deadline
                 FROM product_creation_jobs WHERE status = 'accepted' AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?1) AND (?2 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
                 UNION ALL SELECT retry_at_unix_micros
                 FROM product_creation_jobs WHERE status = 'retry_scheduled' AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?1) AND (?2 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
                 UNION ALL SELECT claim_lease_until_unix_micros FROM product_creation_jobs WHERE status = 'claimed' AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?1) AND (?2 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id))
                   AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
                 UNION ALL SELECT CASE
                     WHEN delivery_retry_at_unix_micros IS NULL THEN claim_lease_until_unix_micros
                     WHEN claim_lease_until_unix_micros IS NULL THEN delivery_retry_at_unix_micros
                     WHEN delivery_retry_at_unix_micros > claim_lease_until_unix_micros THEN delivery_retry_at_unix_micros
                     ELSE claim_lease_until_unix_micros
                 END FROM product_creation_jobs
                 WHERE status = 'delivery_pending'
                   AND (NOT EXISTS (SELECT 1 FROM product_creation_projects p WHERE p.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR request_id = ?1)
                   AND (?2 OR NOT EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id) OR EXISTS (SELECT 1 FROM managed_project_members m WHERE m.request_id = product_creation_jobs.request_id AND (m.delivery_claim_state = 'reconcile' OR (m.delivery_claim_state = 'delivery' AND product_creation_jobs.delivery_attempt_count >= 4))))
                   AND EXISTS (
                       SELECT 1 FROM conversations c
                       WHERE c.id = product_creation_jobs.published_conversation_id
                   )
                 UNION ALL
                 SELECT CASE
                            WHEN cleanup_lease_until_unix_micros IS NOT NULL
                            THEN cleanup_lease_until_unix_micros
                            ELSE updated_at_unix_micros
                        END AS deadline
                 FROM product_creation_jobs
                 WHERE status IN ('cancelling', 'deletion_pending')
                   AND NOT EXISTS (SELECT 1 FROM project_unowned_preparations u WHERE u.request_id = product_creation_jobs.request_id)
               AND NOT EXISTS (SELECT 1 FROM product_creation_project_effect_admissions a WHERE a.request_id = product_creation_jobs.request_id)
                   AND (EXISTS (SELECT 1 FROM project_parent_first_preparations p WHERE p.request_id = product_creation_jobs.request_id)
                        OR NOT EXISTS (SELECT 1 FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = product_creation_jobs.request_id))
             )",
        )
        .bind(self.private_worker_project_request())
        .bind(managed_enabled)
        .fetch_one(&self.pool)
        .await?;
        Ok(deadline.map(unix_micros_to_datetime).transpose()?)
    }

    pub async fn recent_distinct_management_roots(&self, limit: usize) -> DbResult<Vec<String>> {
        let rows = sqlx::query_scalar::<_, String>(
            "SELECT COALESCE(project.canonical_path, job.staging_repo_root) AS management_root
             FROM conversations conversation
             JOIN product_conversations product
               ON product.id = conversation.product_conversation_id
              AND product.kind = 'ordinary'
              AND product.ordinary_lifecycle IN ('open', 'history')
             JOIN work_scopes scope ON scope.id = conversation.work_scope_id
             LEFT JOIN projects project ON project.id = conversation.project_id
             LEFT JOIN product_creation_jobs job
               ON job.published_conversation_id = conversation.id
              AND job.status = 'published'
             WHERE conversation.user_initiated = 1 AND conversation.runtime_role = 'user'
               AND COALESCE(project.canonical_path, job.staging_repo_root) IS NOT NULL
             GROUP BY management_root
             ORDER BY COUNT(DISTINCT conversation.product_conversation_id) DESC,
                      MAX(conversation.updated_at) DESC,
                      management_root DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().take(limit).collect())
    }
}

#[cfg(test)]
mod product_creation_tests {
    use super::*;
    use phoenix_core::domain::db_schema::{Message, MessageContent, UserContent};
    use phoenix_core::domain::sm_state::ConvState;
    use phoenix_core::llm_language::LlmLanguage;

    #[test]
    fn creation_locators_reject_empty_and_nul_text() {
        assert!(valid_creation_locator("source"));
        assert!(!valid_creation_locator("  "));
        assert!(!valid_creation_locator("\0source"));
        assert!(!valid_creation_locator("source\0suffix"));
    }

    #[tokio::test]
    async fn peer_project_options_match_coordinator_order_and_page_limit_without_a_transcript() {
        use crate::federation_conversation_authority::enroll_test_peer;

        let db = Database::open_in_memory().await.unwrap();
        let gc = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let authority = enroll_test_peer(&db, InstanceId::new(), b"options-peer").await;
        for index in (0..70).rev() {
            sqlx::query(
                "INSERT INTO projects (id, canonical_path, main_ref, created_at) VALUES (?1, ?2, 'main', '2026-01-01T00:00:00Z')",
            )
            .bind(format!("project-{index:03}"))
            .bind(format!("/repo/{index:03}"))
            .execute(&db.pool)
            .await
            .unwrap();
        }

        let coordinator_first = db
            .product_creation_project_options_as_coordinator(&gc.id, None)
            .await
            .unwrap();
        let peer_first = db
            .product_creation_project_options_as_federation(&authority, None)
            .await
            .unwrap();
        assert_eq!(peer_first, coordinator_first);
        assert_eq!(peer_first.len(), 64);
        assert_eq!(
            peer_first.first().unwrap(),
            &("project-000".into(), "/repo/000".into())
        );
        assert_eq!(
            peer_first.last().unwrap(),
            &("project-063".into(), "/repo/063".into())
        );

        let cursor = peer_first.last().unwrap().0.as_str();
        let coordinator_second = db
            .product_creation_project_options_as_coordinator(&gc.id, Some(cursor))
            .await
            .unwrap();
        let peer_second = db
            .product_creation_project_options_as_federation(&authority, Some(cursor))
            .await
            .unwrap();
        assert_eq!(peer_second, coordinator_second);
        assert_eq!(peer_second.len(), 6);
        assert_eq!(peer_second.first().unwrap().0, "project-064");
        assert_eq!(peer_second.last().unwrap().0, "project-069");
        assert!(db
            .product_creation_project_options_as_federation(&authority, Some("project-999"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn peer_project_options_reject_wrong_and_rotated_credentials_before_project_read() {
        use crate::federation_conversation_authority::enroll_test_peer;
        use phoenix_core::domain::instance_identity::FederationCredentialVerifier;

        let db = Database::open_in_memory().await.unwrap();
        let caller = InstanceId::new();
        let original = enroll_test_peer(&db, caller, b"options-original").await;
        let wrong: FederationConversationAuthority = FederationSendAuthority::new(
            caller,
            FederationCredentialVerifier::from_bearer(b"options-wrong"),
        )
        .into();
        let replacement = enroll_test_peer(&db, caller, b"options-replacement").await;
        assert!(db
            .product_creation_project_options_as_federation(&replacement, None)
            .await
            .unwrap()
            .is_empty());

        // Missing projects would make an attempted read fail with SQLx rather than authority failure.
        sqlx::query("DROP TABLE projects")
            .execute(&db.pool)
            .await
            .unwrap();
        for cursor in [None, Some("project-000"), Some("project-999")] {
            assert!(matches!(
                db.product_creation_project_options_as_federation(&wrong, cursor)
                    .await,
                Err(DbError::FederationSendAuthorityInactive)
            ));
            assert!(matches!(
                db.product_creation_project_options_as_federation(&original, cursor)
                    .await,
                Err(DbError::FederationSendAuthorityInactive)
            ));
        }
    }

    #[tokio::test]
    async fn federated_creation_reports_lost_commit_acknowledgement_as_unclassified() {
        use crate::federation_conversation_authority::enroll_test_peer;
        use crate::workflow::LocalAuthorityResult;
        use phoenix_core::domain::db_schema::SourceToolCall;

        let db = Database::open_in_memory().await.unwrap();
        let caller = InstanceId::new();
        let authority = enroll_test_peer(&db, caller, b"creation-lost-ack").await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut candidate = intent("/repo/federated", "ambiguous acceptance");
        candidate.origin = ProductCreationOrigin::FederatedConversation {
            source_instance_id: caller,
            product_conversation_id: ProductConversationId::new(),
            transcript_id: "source-transcript".into(),
            source_call: SourceToolCall {
                message_id: "source-message".into(),
                tool_use_id: "source-tool".into(),
            },
        };

        let expected = candidate.clone();
        let result = db
            .accept_product_creation_authorized(
                &request_id,
                None,
                Some(&authority),
                |_| Ok(candidate.clone()),
                ProductCreationCommit::LoseAcknowledgement,
            )
            .await;

        assert!(matches!(
            result,
            LocalAuthorityResult::DurableFactUnclassified
        ));
        let durable = db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .expect("commit persisted the accepted row");
        assert_eq!(durable.status, "accepted");
        assert_eq!(durable.intent.cwd, expected.cwd);
        assert_eq!(durable.intent.objective, expected.objective);
        assert_eq!(durable.intent.origin, expected.origin);
        assert_eq!(durable.intent.model, expected.model);
        assert_eq!(durable.intent.effort, expected.effort);
        assert_eq!(durable.intent.llm_language, expected.llm_language);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn federated_creation_is_peer_owned_accepted_only_and_never_resolves_foreign_sources() {
        use crate::federation_conversation_authority::enroll_test_peer;
        use phoenix_core::domain::db_schema::{InputOrigin, SourceToolCall};
        let db = Database::open_in_memory().await.unwrap();
        let caller = InstanceId::new();
        let authority = enroll_test_peer(&db, caller, b"create-peer").await;
        let other = enroll_test_peer(&db, InstanceId::new(), b"other-peer").await;
        let mut native = intent("/repo/native", "foreign objective");
        native.origin = ProductCreationOrigin::FederatedConversation {
            source_instance_id: caller,
            product_conversation_id: ProductConversationId::new(),
            transcript_id: "foreign-transcript-not-in-destination".into(),
            source_call: SourceToolCall {
                message_id: "foreign-message".into(),
                tool_use_id: "foreign-tool".into(),
            },
        };
        let request = uuid::Uuid::new_v4().to_string();
        let ProductCreationAcceptOutcome::Accepted(first) = db
            .accept_product_creation_as_federation(&authority, &request, |_| Ok(native.clone()))
            .await
            .established()
            .expect("creation outcome classified")
            .unwrap()
        else {
            panic!("expected accepted")
        };
        assert_eq!(first.status, "accepted");
        assert!(first.published_conversation_id.is_none());
        assert_eq!(first.intent.origin, native.origin);
        assert!(
            matches!(native.origin.input_origin(), InputOrigin::RemoteCoordinator { instance_id, .. } if instance_id == caller)
        );
        assert!(db
            .read_public_product_creation_status(&request)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            db.get_product_creation_job(&request)
                .await
                .unwrap()
                .unwrap()
                .intent
                .origin,
            native.origin
        );
        let gc = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        assert!(db
            .get_product_creation_job_as_coordinator(&gc.id, &request)
            .await
            .is_err());
        assert!(db
            .read_product_creation_status_as_coordinator(&gc.id, &request)
            .await
            .is_err());
        assert!(matches!(
            db.accept_product_creation_as_federation(&authority, &request, |_| Ok(native.clone()))
                .await
                .established()
                .expect("creation outcome classified")
                .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        let mut changed = native.clone();
        if let ProductCreationOrigin::FederatedConversation { source_call, .. } =
            &mut changed.origin
        {
            source_call.message_id = "retry-message".into();
            source_call.tool_use_id = "retry-tool".into();
        }
        let ProductCreationAcceptOutcome::Replayed(replayed) = db
            .accept_product_creation_as_federation(&authority, &request, |_| Ok(changed.clone()))
            .await
            .established()
            .expect("creation outcome classified")
            .unwrap()
        else {
            panic!("same-owner retry with a new call locator must replay")
        };
        assert_eq!(
            replayed.product_conversation_id,
            first.product_conversation_id
        );
        assert_eq!(replayed.intent, native);
        assert_eq!(
            replayed.intent.origin.input_origin(),
            native.origin.input_origin()
        );
        for field in ["instance", "product", "transcript"] {
            let mut changed_owner = native.clone();
            let ProductCreationOrigin::FederatedConversation {
                source_instance_id,
                product_conversation_id,
                transcript_id,
                ..
            } = &mut changed_owner.origin
            else {
                unreachable!()
            };
            match field {
                "instance" => *source_instance_id = InstanceId::new(),
                "product" => *product_conversation_id = ProductConversationId::new(),
                "transcript" => *transcript_id = "different-transcript".into(),
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    db.accept_product_creation_as_federation(&authority, &request, |_| Ok(
                        changed_owner.clone()
                    ))
                    .await
                    .established()
                    .expect("creation outcome classified")
                    .unwrap(),
                    ProductCreationAcceptOutcome::Conflict
                ),
                "changed {field} must conflict"
            );
        }
        let mut changed_intent = native.clone();
        changed_intent.objective = "different objective".into();
        assert!(matches!(
            db.accept_product_creation_as_federation(&authority, &request, |_| Ok(
                changed_intent.clone()
            ))
            .await
            .established()
            .expect("creation outcome classified")
            .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        assert!(db
            .get_product_creation_job_as_federation(&other, &request)
            .await
            .is_err());
        assert!(db
            .read_product_creation_status_as_federation(&other, &request)
            .await
            .is_err());
        assert!(matches!(
            db.accept_product_creation_as_federation(&other, &request, |_| panic!(
                "must not expose another owner's receipt"
            ))
            .await
            .established()
            .expect("pre-durability error classified"),
            Err(DbError::ProductCreationRequestConflict)
        ));
        assert_eq!(
            db.get_product_creation_job_as_federation(&authority, &request)
                .await
                .unwrap()
                .unwrap()
                .intent
                .origin,
            native.origin
        );
        assert_eq!(
            db.read_product_creation_status_as_federation(&authority, &request)
                .await
                .unwrap()
                .unwrap()
                .status,
            "accepted"
        );
        assert!(db
            .accept_product_creation(&uuid::Uuid::new_v4().to_string(), &native)
            .await
            .is_err());
        let replacement = enroll_test_peer(&db, caller, b"rotated-create-peer").await;
        assert!(db
            .get_product_creation_job_as_federation(&authority, &request)
            .await
            .is_err());
        assert!(db
            .read_product_creation_status_as_federation(&authority, &request)
            .await
            .is_err());
        assert!(db
            .accept_product_creation_as_federation(&authority, &request, |_| Ok(native.clone()))
            .await
            .established()
            .expect("pre-durability error classified")
            .is_err());
        assert!(matches!(
            db.accept_product_creation_as_federation(
                &replacement,
                &request,
                |_| Ok(native.clone())
            )
            .await
            .established()
            .expect("pre-durability error classified")
            .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
    }

    #[tokio::test]
    async fn local_creation_rejects_foreign_instance_even_for_current_coordinator() {
        use phoenix_core::domain::db_schema::SourceToolCall;
        let db = Database::open_in_memory().await.unwrap();
        let gc = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let mut local = intent("/repo/local", "objective");
        local.origin = ProductCreationOrigin::InternalConversation {
            source_instance_id: InstanceId::new(),
            product_conversation_id: gc.product_conversation_id.clone(),
            transcript_id: gc.id.clone(),
            source_call: SourceToolCall {
                message_id: "message".into(),
                tool_use_id: "tool".into(),
            },
        };
        assert!(matches!(
            db.accept_product_creation_resolved("wrong-instance", Some(&gc.id), |_| Ok(
                local.clone()
            ))
            .await,
            Err(DbError::CurrentCoordinatorRequired)
        ));
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn product_creation_origin_decode_requires_an_exact_discriminator_and_shape() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let local = InstanceId::new().to_string();
        let complete = [
            Some(local.clone()),
            Some("pc_native".to_owned()),
            Some("transcript".to_owned()),
            Some("message".to_owned()),
            Some("tool".to_owned()),
        ];

        for kind in ["internal_conversation", "federated_conversation"] {
            let row = sqlx::query("SELECT ?1 AS objective_origin, ?2 AS objective_source_instance_id, ?3 AS objective_source_product_conversation_id, ?4 AS objective_source_transcript_id, ?5 AS objective_source_message_id, ?6 AS objective_source_tool_use_id, NULL AS objective_slack_request_id")
                .bind(kind).bind(&complete[0]).bind(&complete[1]).bind(&complete[2]).bind(&complete[3]).bind(&complete[4]).fetch_one(&pool).await.unwrap();
            assert!(matches!(
                (kind, ProductCreationOrigin::from_row(&row).unwrap()),
                (
                    "internal_conversation",
                    ProductCreationOrigin::InternalConversation { .. }
                ) | (
                    "federated_conversation",
                    ProductCreationOrigin::FederatedConversation { .. }
                )
            ));

            for malformed in [
                [
                    None,
                    complete[1].clone(),
                    complete[2].clone(),
                    complete[3].clone(),
                    complete[4].clone(),
                ],
                [
                    complete[0].clone(),
                    None,
                    complete[2].clone(),
                    complete[3].clone(),
                    complete[4].clone(),
                ],
                [
                    complete[0].clone(),
                    complete[1].clone(),
                    Some(" \t ".into()),
                    complete[3].clone(),
                    complete[4].clone(),
                ],
                [
                    complete[0].clone(),
                    complete[1].clone(),
                    complete[2].clone(),
                    Some("message\0id".into()),
                    complete[4].clone(),
                ],
                [
                    Some("not-an-instance".into()),
                    complete[1].clone(),
                    complete[2].clone(),
                    complete[3].clone(),
                    complete[4].clone(),
                ],
            ] {
                let row = sqlx::query("SELECT ?1 AS objective_origin, ?2 AS objective_source_instance_id, ?3 AS objective_source_product_conversation_id, ?4 AS objective_source_transcript_id, ?5 AS objective_source_message_id, ?6 AS objective_source_tool_use_id, NULL AS objective_slack_request_id")
                    .bind(kind).bind(&malformed[0]).bind(&malformed[1]).bind(&malformed[2]).bind(&malformed[3]).bind(&malformed[4]).fetch_one(&pool).await.unwrap();
                assert!(ProductCreationOrigin::from_row(&row).is_err());
            }
        }

        let raw = [
            "raw\0product".to_owned(),
            "\t".to_owned(),
            "  message  ".to_owned(),
            "tool".to_owned(),
        ];
        let row = sqlx::query("SELECT 'historical_internal' AS objective_origin, NULL AS objective_source_instance_id, ?1 AS objective_source_product_conversation_id, ?2 AS objective_source_transcript_id, ?3 AS objective_source_message_id, ?4 AS objective_source_tool_use_id, NULL AS objective_slack_request_id")
            .bind(&raw[0]).bind(&raw[1]).bind(&raw[2]).bind(&raw[3])
            .fetch_one(&pool).await.unwrap();
        let historical = ProductCreationOrigin::from_row(&row).unwrap();
        let ProductCreationOrigin::HistoricalInternal(origin) = &historical else {
            panic!("historical discriminator must decode to the explicit historical origin");
        };
        assert_eq!(origin.product_conversation_id(), raw[0].as_bytes());
        assert_eq!(origin.transcript_id(), raw[1].as_bytes());
        assert_eq!(origin.message_id(), raw[2].as_bytes());
        assert_eq!(origin.tool_use_id(), raw[3].as_bytes());
        assert_eq!(historical.as_str(), "historical_internal");
        assert_eq!(
            historical.input_origin(),
            phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical
        );

        let raw_optional = raw.clone().map(Some);
        for (kind, instance, slack, locators) in [
            (
                "historical_internal",
                Some(local.as_str()),
                None,
                raw_optional.to_vec(),
            ),
            (
                "historical_internal",
                None,
                Some("slack-request"),
                raw_optional.to_vec(),
            ),
            ("historical_internal", None, None, complete[1..].to_vec()),
            (
                "historical_internal",
                None,
                None,
                [
                    None,
                    raw_optional[1].clone(),
                    raw_optional[2].clone(),
                    raw_optional[3].clone(),
                ]
                .to_vec(),
            ),
            (
                "historical_internal",
                None,
                None,
                [
                    Some("   ".into()),
                    raw_optional[1].clone(),
                    raw_optional[2].clone(),
                    raw_optional[3].clone(),
                ]
                .to_vec(),
            ),
            ("internal_conversation", None, None, raw_optional.to_vec()),
            ("federated_conversation", None, None, raw_optional.to_vec()),
            (
                "internal_conversation",
                Some(local.as_str()),
                Some("slack-request"),
                complete[1..].to_vec(),
            ),
        ] {
            let row = sqlx::query("SELECT ?1 AS objective_origin, ?2 AS objective_source_instance_id, ?3 AS objective_source_product_conversation_id, ?4 AS objective_source_transcript_id, ?5 AS objective_source_message_id, ?6 AS objective_source_tool_use_id, ?7 AS objective_slack_request_id")
                .bind(kind).bind(instance).bind(&locators[0]).bind(&locators[1]).bind(&locators[2]).bind(&locators[3]).bind(slack)
                .fetch_one(&pool).await.unwrap();
            assert!(ProductCreationOrigin::from_row(&row).is_err());
        }

        let row = sqlx::query("SELECT 'unknown-origin' AS objective_origin, NULL AS objective_source_instance_id, NULL AS objective_source_product_conversation_id, NULL AS objective_source_transcript_id, NULL AS objective_source_message_id, NULL AS objective_source_tool_use_id, NULL AS objective_slack_request_id").fetch_one(&pool).await.unwrap();
        assert!(ProductCreationOrigin::from_row(&row).is_err());
    }

    #[tokio::test]
    async fn historical_creation_reads_invalid_utf8_text_without_qualifying_it() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let raw = [
            b"pc\xff\0source".as_slice(),
            b"transcript\xfe".as_slice(),
            b"message\x80".as_slice(),
            b"tool\xc0".as_slice(),
        ];
        let query = "SELECT ?1 AS objective_origin, ?2 AS objective_source_instance_id,
            CAST(?3 AS TEXT) AS objective_source_product_conversation_id,
            CAST(?4 AS TEXT) AS objective_source_transcript_id,
            CAST(?5 AS TEXT) AS objective_source_message_id,
            CAST(?6 AS TEXT) AS objective_source_tool_use_id,
            NULL AS objective_slack_request_id";
        let row = sqlx::query(query)
            .bind("historical_internal")
            .bind(None::<&str>)
            .bind(raw[0])
            .bind(raw[1])
            .bind(raw[2])
            .bind(raw[3])
            .fetch_one(&pool)
            .await
            .unwrap();
        let ProductCreationOrigin::HistoricalInternal(origin) =
            ProductCreationOrigin::from_row(&row).unwrap()
        else {
            panic!("invalid UTF-8 historical TEXT must remain untrusted");
        };
        assert_eq!(origin.product_conversation_id(), raw[0]);
        assert_eq!(origin.transcript_id(), raw[1]);
        assert_eq!(origin.message_id(), raw[2]);
        assert_eq!(origin.tool_use_id(), raw[3]);

        let row = sqlx::query(query)
            .bind("internal_conversation")
            .bind(InstanceId::new().to_string())
            .bind(raw[0])
            .bind(raw[1])
            .bind(raw[2])
            .bind(raw[3])
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(ProductCreationOrigin::from_row(&row).is_err());
    }

    #[tokio::test]
    async fn historical_internal_origin_cannot_create_a_new_job() {
        let db = Database::open_in_memory().await.unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut candidate = intent("/repo/historical", "objective");
        candidate.origin =
            ProductCreationOrigin::HistoricalInternal(HistoricalInternalCreationOrigin::decoded(
                "pc_source".into(),
                " \t ".into(),
                "message".into(),
                "tool".into(),
            ));

        assert!(matches!(
            db.accept_product_creation(&request_id, &candidate).await,
            Err(DbError::ProductCreationIntentInvalid(_))
        ));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM product_creation_jobs WHERE request_id = ?1")
                .bind(&request_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    async fn advance_to_metadata(db: &Database, request_id: &str, claim: &ProductCreationClaim) {
        use ProductCreationProvisioningStage as Stage;
        for stage in [
            Stage::ResolveRepository,
            Stage::ResolveStartingPin,
            Stage::MaterializeWorktree,
            Stage::FinalizeAttachments,
            Stage::CommitMetadata,
        ] {
            assert!(db
                .advance_product_creation_provisioning_stage(request_id, claim, stage)
                .await
                .unwrap());
        }
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "Checks retained identity through publication, deletion and replay"
    )]
    async fn coordinator_creation_history_survives_target_deletion_and_replays_identity() {
        use phoenix_core::domain::db_schema::SourceToolCall;

        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut accepted_intent = intent("/repo/history", "historical objective");
        accepted_intent.origin = ProductCreationOrigin::InternalConversation {
            source_instance_id: db.instance_id().await.unwrap(),
            product_conversation_id: coordinator.product_conversation_id.clone(),
            transcript_id: coordinator.id.clone(),
            source_call: SourceToolCall {
                message_id: "history-message".into(),
                tool_use_id: "history-call".into(),
            },
        };
        db.accept_product_creation_resolved(&request_id, Some(&coordinator.id), |_| {
            Ok(accepted_intent.clone())
        })
        .await
        .unwrap();
        let claimed = db
            .claim_next_product_creation(
                "history-worker",
                "history-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let job = db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        let conversation_id = format!("history-{}", uuid::Uuid::new_v4());
        advance_to_metadata(&db, &request_id, &claimed.claim).await;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: request_id.clone(),
                claim: claimed.claim,
                conversation: published_conversation(
                    &conversation_id,
                    job.product_conversation_id.clone(),
                    WorkScopeId::new(),
                    "/repo/history",
                ),
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/history".into(),
                },
                git_publication: None,
            })
            .await
            .unwrap());

        db.delete_conversation(&conversation_id).await.unwrap();
        let snapshot = db
            .read_product_creation_status_as_coordinator(&coordinator.id, &request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.request_id, request_id);
        assert_eq!(
            snapshot.product_conversation_id,
            job.product_conversation_id
        );
        let retained = db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.intent.objective, "historical objective");
        assert_eq!(retained.intent.origin, accepted_intent.origin);
        assert!(matches!(
            snapshot.publication,
            Some(ProductCreationPublicationRead::Historical { conversation_id: id }) if id == conversation_id
        ));
        assert_eq!(
            snapshot.initial_objective_execution,
            ProductCreationInitialExecution::Unavailable
        );
        let ProductCreationAcceptOutcome::Replayed(replay) = db
            .accept_product_creation_resolved(&request_id, Some(&coordinator.id), |_| {
                Ok(accepted_intent.clone())
            })
            .await
            .unwrap()
        else {
            panic!("identical request must replay historical creation");
        };
        assert_eq!(replay.product_conversation_id, job.product_conversation_id);
        let mut changed = accepted_intent;
        changed.objective = "changed objective".into();
        assert!(matches!(
            db.accept_product_creation_resolved(&request_id, Some(&coordinator.id), |_| {
                Ok(changed.clone())
            })
            .await
            .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        assert!(db
            .claim_next_product_creation(
                "history-replay-worker",
                "history-replay-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn coordinator_creation_history_deletion_fences_queued_delivery_and_recovery() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "coordinator_creation_history_delivery").await;
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let pending = db
            .read_product_creation_status_as_coordinator(&coordinator.id, &delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.status, "delivery_pending");
        assert!(pending.publication.is_none());
        let conversation_id = delivery
            .job
            .published_conversation_id
            .clone()
            .expect("staged job has a published transcript");
        assert!(db.next_product_creation_deadline().await.unwrap().is_some());
        db.delete_conversation(&conversation_id).await.unwrap();
        assert_eq!(db.next_product_creation_deadline().await.unwrap(), None);
        let history = db
            .read_product_creation_status_as_coordinator(&coordinator.id, &delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(history.status, "delivery_pending");
        assert!(matches!(history.publication,
            Some(ProductCreationPublicationRead::Historical { conversation_id: original })
                if original == conversation_id));
        assert!(db
            .append_product_creation_steering_entry(
                &delivery,
                &delivery_entry(&delivery),
                &format!("product-create:{}", delivery.job.request_id),
            )
            .await
            .is_err());

        assert!(!db
            .renew_product_creation_claim(
                &delivery.job.request_id,
                &delivery.claim,
                phoenix_time::utc_now(),
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap());
        assert!(!db
            .complete_product_creation_delivery(
                &delivery.job.request_id,
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact(format!(
                    "product-create:{}",
                    delivery.job.request_id
                )),
                &delivery.job.intent.live_intent().unwrap(),
            )
            .await
            .unwrap());
        assert!(!db
            .schedule_product_creation_delivery_retry(
                &delivery.job.request_id,
                &delivery.claim,
                "target deleted",
                phoenix_time::utc_now(),
            )
            .await
            .unwrap());
        assert!(db
            .claim_next_product_creation_delivery(
                "history-recovery",
                "history-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap()
            .is_none());
        assert!(!db
            .retry_failed_product_creation_delivery(&delivery.job.request_id)
            .await
            .unwrap());
        assert!(!db
            .product_creation_delivery_retryable(&delivery.job.request_id)
            .await
            .unwrap());
        assert!(!db
            .list_product_creation_recovery_jobs(None)
            .await
            .unwrap()
            .iter()
            .any(|job| job.request_id == delivery.job.request_id));
    }

    #[tokio::test]
    async fn coordinator_creation_status_decodes_ordered_image_rows() {
        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let mut request = intent("/tmp", "ordered images");
        request.images = vec![
            ProductCreationImage {
                media_type: "image/png".into(),
                data: "first".into(),
            },
            ProductCreationImage {
                media_type: "image/jpeg".into(),
                data: "second".into(),
            },
        ];
        let request_id = uuid::Uuid::new_v4().to_string();
        db.accept_product_creation(&request_id, &request)
            .await
            .unwrap();
        let read = db
            .get_product_creation_job_as_coordinator(&coordinator.id, &request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            read.intent.images,
            StoredProductCreationImages::Live(request.images)
        );
        assert_eq!(read.intent.origin, ProductCreationOrigin::UserApi);
        assert!(matches!(
            db.get_product_creation_job_as_coordinator("not-current-gc", &request_id)
                .await,
            Err(DbError::CurrentCoordinatorRequired)
        ));
    }

    #[tokio::test]
    async fn coordinator_creation_snapshot_denies_predecessor_and_revoked_heads() {
        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        db.accept_product_creation(&request_id, &intent("/tmp", "snapshot authority"))
            .await
            .unwrap();
        db.update_conversation_state(
            &coordinator.id,
            &ConvState::ContextExhausted {
                summary: "continue coordinator".into(),
            },
        )
        .await
        .unwrap();
        let crate::ContinueOutcome::Created(successor) =
            db.continue_conversation(&coordinator.id).await.unwrap()
        else {
            panic!("expected a Coordinator successor");
        };
        for request in [request_id.as_str(), "missing-request"] {
            for caller in [coordinator.id.as_str(), "ordinary-or-missing"] {
                assert!(matches!(
                    db.read_product_creation_status_as_coordinator(caller, request)
                        .await,
                    Err(DbError::CurrentCoordinatorRequired)
                ));
            }
        }
        let status = db
            .read_product_creation_status_as_coordinator(&successor.id, &request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.status, "accepted");
        assert_eq!(status.request_id, request_id);
        assert!(db
            .read_product_creation_status_as_coordinator(&successor.id, "missing-request")
            .await
            .unwrap()
            .is_none());
        sqlx::query("UPDATE conversations SET coordinator_head = 0 WHERE id = ?1")
            .bind(&successor.id)
            .execute(db.pool())
            .await
            .unwrap();
        for request in [request_id.as_str(), "missing-request"] {
            assert!(matches!(
                db.read_product_creation_status_as_coordinator(&successor.id, request)
                    .await,
                Err(DbError::CurrentCoordinatorRequired)
            ));
        }
    }

    async fn complete_queued_creation(db: &Database, delivery: &ClaimedProductCreationJob) {
        let fingerprint = format!("product-create:{}", delivery.job.request_id);
        db.append_product_creation_steering_entry(
            delivery,
            &delivery_entry(delivery),
            &fingerprint,
        )
        .await
        .unwrap();
        assert!(db
            .complete_product_creation_delivery(
                &delivery.job.request_id,
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact(fingerprint),
                &delivery.job.intent.live_intent().unwrap(),
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn public_creation_status_retains_original_after_deletion() {
        let db = Database::open_in_memory().await.unwrap();
        assert!(db
            .read_public_product_creation_status("unknown")
            .await
            .unwrap()
            .is_none());
        let request_id = uuid::Uuid::new_v4().to_string();
        let delivery = staged_delivery(&db, &request_id).await;
        let original = delivery.job.published_conversation_id.clone().unwrap();
        let staged = db
            .read_public_product_creation_status(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(staged.job.status, "delivery_pending");
        assert!(staged.publication.is_none());

        complete_queued_creation(&db, &delivery).await;
        let live = db
            .read_public_product_creation_status(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live.job.status, "published");
        assert!(
            matches!(live.publication, Some(ProductCreationPublicationRead::Available {
            conversation_id, ..
        }) if conversation_id == original)
        );

        db.delete_conversation(&original).await.unwrap();
        let historical = db
            .read_public_product_creation_status(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(historical.job.request_id, request_id);
        assert_eq!(
            historical.job.product_conversation_id,
            delivery.job.product_conversation_id
        );
        assert!(
            matches!(historical.publication, Some(ProductCreationPublicationRead::Historical {
            conversation_id
        }) if conversation_id == original)
        );
    }

    #[tokio::test]
    async fn coordinator_creation_snapshot_does_not_mix_acceptance_with_committed_publication() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_migrated_for_test(
            dir.path().join("creation-snapshot.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        db.accept_product_creation(&request_id, &intent("/repo/a", "inspect repository"))
            .await
            .unwrap();
        let snapshot = db
            .read_product_creation_status_as_coordinator_inner(
                &coordinator.id,
                &request_id,
                Some(Box::pin(async {
                    let delivery = staged_delivery(&db, &request_id).await;
                    complete_queued_creation(&db, &delivery).await;
                })),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.status, "accepted");
        assert_eq!(
            snapshot.provisioning_stage,
            ProductCreationProvisioningStage::ValidateIntent
        );
        assert!(snapshot.publication.is_none());
        assert_eq!(
            snapshot.initial_objective_execution,
            ProductCreationInitialExecution::Unavailable
        );
        let fresh = db
            .read_product_creation_status_as_coordinator(&coordinator.id, &request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.status, "published");
        assert_eq!(
            fresh.provisioning_stage,
            ProductCreationProvisioningStage::FinalizePublication
        );
        assert!(fresh.publication.is_some());
        assert_eq!(
            fresh.initial_objective_execution,
            ProductCreationInitialExecution::Queued
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn coordinator_creation_snapshot_keeps_execution_route_and_authority_coherent() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_migrated_for_test(
            dir.path().join("execution-snapshot.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let delivery = staged_delivery(&db, &request_id).await;
        let pending = db
            .read_product_creation_status_as_coordinator(&coordinator.id, &request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.status, "delivery_pending");
        assert!(pending.publication.is_none());
        assert_eq!(
            pending.initial_objective_execution,
            ProductCreationInitialExecution::Unavailable
        );
        complete_queued_creation(&db, &delivery).await;
        let conversation_id = delivery.job.published_conversation_id.clone().unwrap();
        let old_slug = db.get_conversation(&conversation_id).await.unwrap().slug;
        let snapshot = db
            .read_product_creation_status_as_coordinator_inner(
                &coordinator.id,
                &request_id,
                Some(Box::pin(async {
                    let content = MessageContent::User(UserContent::new(delivery.job.intent.objective.clone()));
                    let message = Message {
                        message_id: request_id.clone(),
                        conversation_id: conversation_id.clone(),
                        sequence_id: 1,
                        origin: delivery.job.intent.origin.input_origin(),
                        message_type: content.message_type(),
                        content,
                        display_data: None,
                        usage_data: None,
                        created_at: phoenix_time::utc_now(),
                    };
                    db.commit_steering_drain(
                        &conversation_id,
                        &[message],
                        &ConvState::LlmRequesting { attempt: 0 },
                        phoenix_time::utc_now(),
                    )
                    .await
                    .unwrap();
                    let mut writer = db.pool.begin().await.unwrap();
                    sqlx::query("UPDATE conversations SET slug = 'snapshot-renamed', name_revision = name_revision + 1 WHERE id = ?1")
                        .bind(&conversation_id)
                        .execute(&mut *writer)
                        .await
                        .unwrap();
                    sqlx::query("UPDATE conversations SET coordinator_head = 0 WHERE id = ?1")
                        .bind(&coordinator.id)
                        .execute(&mut *writer)
                        .await
                        .unwrap();
                    writer.commit().await.unwrap();
                })),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.status, "published");
        assert_eq!(
            snapshot.initial_objective_execution,
            ProductCreationInitialExecution::Queued
        );
        let ProductCreationPublicationRead::Available {
            conversation_id: published_conversation_id,
            aggregate,
        } = snapshot.publication.unwrap()
        else {
            panic!("live publication must include its aggregate");
        };
        assert_eq!(published_conversation_id, conversation_id);
        assert_eq!(aggregate.root.conversation.slug, old_slug);
        assert!(matches!(aggregate.root.conversation.state, ConvState::Idle));
        assert_eq!(
            db.product_creation_initial_execution(&request_id)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Running
        );
        assert_eq!(
            db.get_conversation(&conversation_id)
                .await
                .unwrap()
                .slug
                .as_deref(),
            Some("snapshot-renamed")
        );
        assert!(matches!(
            db.read_product_creation_status_as_coordinator(&coordinator.id, &request_id)
                .await,
            Err(DbError::CurrentCoordinatorRequired)
        ));
    }

    #[test]
    fn retry_identity_includes_access_plan() {
        let stored_with = |access_plan: Option<&str>| {
            let live = intent("/repo", "objective");
            ProductCreationIntent {
                cwd: live.cwd,
                objective: live.objective,
                origin: live.origin,
                model: live.model,
                effort: live.effort,
                access_plan: access_plan.map(String::from),
                llm_language: live.llm_language,
                images: StoredProductCreationImages::Live(live.images),
                workspace: ProductCreationWorkspace::default(),
            }
        };
        let mut retry = intent("/repo", "objective");
        retry.access_plan = Some("codex".to_string());
        assert!(stored_with(Some("codex")).matches_retry(&retry));
        assert!(!stored_with(Some("openai")).matches_retry(&retry));
        assert!(!stored_with(None).matches_retry(&retry));
        assert_eq!(
            stored_with(Some("codex"))
                .live_intent()
                .unwrap()
                .access_plan
                .as_deref(),
            Some("codex")
        );
    }

    #[test]
    fn retry_identity_includes_workspace() {
        let stored_with = |workspace: ProductCreationWorkspace| {
            let live = intent("/repo", "objective");
            ProductCreationIntent {
                cwd: live.cwd,
                objective: live.objective,
                origin: live.origin,
                model: live.model,
                effort: live.effort,
                access_plan: live.access_plan,
                llm_language: live.llm_language,
                images: StoredProductCreationImages::Live(live.images),
                workspace,
            }
        };
        let mut retry = intent("/repo", "objective");
        retry.workspace = ProductCreationWorkspace::UseThisCheckout;
        assert!(stored_with(ProductCreationWorkspace::UseThisCheckout).matches_retry(&retry));
        assert!(!stored_with(ProductCreationWorkspace::ManagedWorktree).matches_retry(&retry));
        retry.workspace = ProductCreationWorkspace::default();
        assert!(!stored_with(ProductCreationWorkspace::UseThisCheckout).matches_retry(&retry));
        assert_eq!(
            stored_with(ProductCreationWorkspace::UseThisCheckout)
                .live_intent()
                .unwrap()
                .workspace,
            ProductCreationWorkspace::UseThisCheckout
        );
    }

    #[tokio::test]
    async fn workspace_round_trips_through_the_job_row() {
        let db = Database::open_in_memory().await.unwrap();
        let checkout = tempfile::tempdir().unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(checkout.path())
            .status()
            .unwrap()
            .success());
        for (request, workspace) in [
            (
                "workspace-managed",
                ProductCreationWorkspace::ManagedWorktree,
            ),
            (
                "workspace-shared",
                ProductCreationWorkspace::UseThisCheckout,
            ),
        ] {
            let mut requested = intent(checkout.path().to_str().unwrap(), request);
            requested.workspace = workspace;
            db.accept_product_creation(request, &requested)
                .await
                .unwrap();
            let stored = db.get_product_creation_job(request).await.unwrap().unwrap();
            assert_eq!(stored.intent.workspace, workspace);
            assert!(matches!(
                db.accept_product_creation(request, &requested)
                    .await
                    .unwrap(),
                ProductCreationAcceptOutcome::Replayed(_)
            ));
            let mut changed = requested.clone();
            changed.workspace = match workspace {
                ProductCreationWorkspace::ManagedWorktree => {
                    ProductCreationWorkspace::UseThisCheckout
                }
                ProductCreationWorkspace::UseThisCheckout => {
                    ProductCreationWorkspace::ManagedWorktree
                }
            };
            assert!(matches!(
                db.accept_product_creation(request, &changed).await.unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
        }
    }

    #[tokio::test]
    async fn an_unowned_directory_cannot_publish_with_git_staging_facts() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-unowned-git", &intent("/repo/a", "unowned"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "req-unowned-git", &claim.claim).await;
        let conversation = published_conversation(
            "conv-unowned-git",
            claim.job.product_conversation_id.clone(),
            WorkScopeId::new(),
            "/repo/a",
        );
        let result = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-unowned-git".to_string(),
                claim: claim.claim,
                conversation,
                authority_kind: AuthorityKind::Direct,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/a".to_string(),
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    exact_checkout_oid: "oid".to_string(),
                    repository_root: "/repo/a".to_string(),
                }),
            })
            .await;
        assert!(
            matches!(result, Err(DbError::Serialization(_))),
            "{result:?}"
        );
        let job = db
            .get_product_creation_job("req-unowned-git")
            .await
            .unwrap()
            .unwrap();
        assert!(job.staging_path.is_none() && job.staging_repo_root.is_none());
    }

    fn intent(request_cwd: &str, objective: &str) -> ProductCreationIntent {
        ProductCreationIntent {
            access_plan: None,
            origin: ProductCreationOrigin::UserApi,
            cwd: request_cwd.to_string(),
            objective: objective.to_string(),
            model: Some("gpt-5".to_string()),
            effort: Some(ModelEffort::High),
            images: vec![ProductCreationImage {
                media_type: "image/png".to_string(),
                data: "abc123".to_string(),
            }],
            llm_language: LlmLanguage::Caveman,
            workspace: ProductCreationWorkspace::default(),
        }
    }

    pub(super) fn published_conversation(
        id: &str,
        product_id: ProductConversationId,
        scope: WorkScopeId,
        cwd: &str,
    ) -> Conversation {
        Conversation {
            id: id.to_string(),
            product_conversation_id: product_id,
            slug: Some(id.to_string()),
            title: Some(id.to_string()),
            cwd: cwd.to_string(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Idle,
            state_updated_at: phoenix_time::utc_now(),
            created_at: phoenix_time::utc_now(),
            updated_at: phoenix_time::utc_now(),
            archived: false,
            model: Some("gpt-5".to_string()),
            effort: Some(ModelEffort::High),
            service_tier: ServiceTier::Standard,
            project_id: None,
            conv_mode: ConvMode::Direct,
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: Some(scope),
            desired_base_branch: None,
            message_count: 0,
            transcript_generation: 1,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id: None,

            llm_language: LlmLanguage::Caveman,
            spawned_from_conversation_id: None,
        }
    }

    async fn seed_staged_dependents(db: &Database, conversation_id: &str) {
        let pool = db.pool();
        sqlx::query("INSERT INTO workflows (workflow_id, profile_kind, profile_version, runtime_acceptance_enabled, external_acceptance_enabled, version, generation, status, snapshot_codec_family, snapshot_codec_version, snapshot_payload, created_at, updated_at) VALUES (52, 'wake', 1, 1, 0, 1, 0, 'Active', 'wake', 1, X'00', 1, 1)")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workflow_effects (workflow_id, effect_id, declared_workflow_version, family, kind, intent_codec_family, intent_codec_version, intent_payload, generation, role, capability_kind, status) VALUES (52, 1, 0, 'wake', 'observe', 'wake', 1, X'01', 0, 'Required', 'ReclaimableObservation', 'Receipted')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO wake_bindings (workflow_id, conversation_id, contract_id, profile_kind, profile_version, work_scope_id, resource_kind, bash_handle_id, registering_tool_use_id, expires_at, resolved_at, prepared_fingerprint, observe_effect_id, created_at) VALUES (52, ?1, 'contract', 'wake', 1, (SELECT work_scope_id FROM conversations WHERE id = ?1), 'Bash', 'b-52', 'tool-52', 100, NULL, 'fingerprint', 1, 1)")
            .bind(conversation_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO messages
            (message_id, conversation_id, sequence_id, message_type, content, created_at)
            VALUES ('staged-message', ?1, 1, 'system', 'staged metadata', '2026-01-01')",
        )
        .bind(conversation_id)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO message_fts(rowid, text) VALUES (52, 'staged metadata')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO message_fts_rows
            (fts_rowid, message_id, chunk_ordinal, conversation_id, message_type, created_at, content_hash)
            VALUES (52, 'staged-message', 0, ?1, 'system', '2026-01-01', 'hash')")
            .bind(conversation_id).execute(pool).await.unwrap();
    }

    async fn assert_staged_dependents(db: &Database, conversation_id: &str, expected: i64) {
        let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM messages WHERE conversation_id = ?1),
                (SELECT COUNT(*) FROM message_fts_rows WHERE conversation_id = ?1),
                (SELECT COUNT(*) FROM message_fts WHERE rowid = 52),
                (SELECT COUNT(*) FROM workflows WHERE workflow_id = 52),
                (SELECT COUNT(*) FROM workflow_effects WHERE workflow_id = 52),
                (SELECT COUNT(*) FROM wake_bindings WHERE conversation_id = ?1)",
        )
        .bind(conversation_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            counts,
            (expected, expected, expected, expected, expected, expected)
        );
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn creation_acceptance_classification_rejects_foreign_receipt_and_retains_removed_queue_receipt(
    ) {
        let db = Database::open_in_memory().await.unwrap();
        let first = staged_delivery(&db, "evidence-first").await;
        let second = staged_delivery(&db, "evidence-second").await;
        let conversation = first.job.published_conversation_id.as_deref().unwrap();
        let foreign = second.job.published_conversation_id.as_deref().unwrap();
        let mut tx = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        assert_eq!(
            Database::classify_creation_acceptance_tx(&mut tx, conversation, "evidence-first")
                .await
                .unwrap(),
            CreationAcceptanceEvidence::Absent
        );
        sqlx::query("INSERT INTO steering_acceptance_receipts(conversation_id, message_id, request_fingerprint) VALUES (?1, ?2, ?3)")
            .bind(conversation).bind("evidence-first").bind("product-create:evidence-first").execute(&mut *tx).await.unwrap();
        assert_eq!(
            Database::classify_creation_acceptance_tx(&mut tx, conversation, "evidence-first")
                .await
                .unwrap(),
            CreationAcceptanceEvidence::Exact
        );
        sqlx::query("INSERT INTO steering_acceptance_receipts(conversation_id, message_id, request_fingerprint) VALUES (?1, ?2, ?3)")
            .bind(foreign).bind("evidence-first").bind("product-create:evidence-first").execute(&mut *tx).await.unwrap();
        assert_eq!(
            Database::classify_creation_acceptance_tx(&mut tx, conversation, "evidence-first")
                .await
                .unwrap(),
            CreationAcceptanceEvidence::Ambiguous
        );
        sqlx::query("DELETE FROM steering_acceptance_receipts WHERE conversation_id = ?1 AND message_id = ?2")
            .bind(foreign).bind("evidence-first").execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO steering_messages(message_id, conversation_id, ordinal, text) VALUES (?1, ?2, 0, 'objective')")
            .bind("evidence-first").bind(conversation).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO messages(message_id, conversation_id, sequence_id, message_type, content, created_at) VALUES (?1, ?2, 0, 'user', '[]', '2026-01-01T00:00:00Z')")
            .bind("evidence-first").bind(conversation).execute(&mut *tx).await.unwrap();
        assert_eq!(
            Database::classify_creation_acceptance_tx(&mut tx, conversation, "evidence-first")
                .await
                .unwrap(),
            CreationAcceptanceEvidence::Ambiguous
        );
    }

    async fn staged_delivery(db: &Database, request_id: &str) -> ClaimedProductCreationJob {
        staged_delivery_with_intent(db, request_id, intent("/repo/a", "inspect repository")).await
    }

    async fn staged_delivery_with_intent(
        db: &Database,
        request_id: &str,
        creation_intent: ProductCreationIntent,
    ) -> ClaimedProductCreationJob {
        db.accept_product_creation(request_id, &creation_intent)
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                request_id,
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(db, request_id, &claimed.claim).await;
        let mut conversation = published_conversation(
            &format!("conversation-{request_id}"),
            claimed.job.product_conversation_id.clone(),
            WorkScopeId::new(),
            "/repo/a",
        );
        conversation.archived = true;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: request_id.to_string(),
                claim: claimed.claim.clone(),
                conversation,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/a".to_string()
                },
                git_publication: None,
            })
            .await
            .unwrap());
        ClaimedProductCreationJob {
            claim: claimed.claim,
            job: db
                .get_product_creation_job(request_id)
                .await
                .unwrap()
                .unwrap(),
        }
    }

    async fn initial_execution_fixture(watched: bool) -> (Database, String, String) {
        initial_execution_fixture_in(Database::open_in_memory().await.unwrap(), watched, None).await
    }

    async fn initial_execution_fixture_in(
        db: Database,
        watched: bool,
        images: Option<Vec<ProductCreationImage>>,
    ) -> (Database, String, String) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut creation_intent = intent("/repo/a", "inspect repository");
        if let Some(images) = images {
            creation_intent.images = images;
        }
        let delivery = staged_delivery_with_intent(&db, &request_id, creation_intent).await;
        let conversation_id = delivery.job.published_conversation_id.clone().unwrap();
        let fingerprint = format!("product-create:{request_id}");
        db.append_product_creation_steering_entry(
            &delivery,
            &delivery_entry(&delivery),
            &fingerprint,
        )
        .await
        .unwrap();
        assert!(db
            .complete_product_creation_delivery(
                &request_id,
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact(fingerprint),
                &delivery.job.intent.live_intent().unwrap()
            )
            .await
            .unwrap());
        assert_eq!(
            db.product_creation_initial_execution(&request_id)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Queued
        );
        if watched {
            db.watch_product_conversation(&delivery.job.product_conversation_id)
                .await
                .unwrap();
        }
        let content = MessageContent::User(UserContent::new(delivery.job.intent.objective.clone()));
        let initial_message = Message {
            message_id: request_id.clone(),
            conversation_id: conversation_id.clone(),
            sequence_id: 1,
            origin: delivery.job.intent.origin.input_origin(),
            message_type: content.message_type(),
            content,
            display_data: None,
            usage_data: None,
            created_at: phoenix_time::utc_now(),
        };
        db.commit_steering_drain(
            &conversation_id,
            &[initial_message],
            &ConvState::LlmRequesting { attempt: 0 },
            phoenix_time::utc_now(),
        )
        .await
        .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request_id)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Running
        );
        (db, request_id, conversation_id)
    }

    #[tokio::test]
    async fn initial_objective_status_distinguishes_publication_live_waits_and_completion() {
        let (db, request, conversation) = initial_execution_fixture(true).await;
        for (state, expected) in [
            (
                ConvState::AwaitingUserResponse {
                    ask_message_id: None,
                    questions: Vec::new(),
                    tool_use_id: "initial-question".into(),
                    request_authority:
                        phoenix_core::domain::sm_state::QuestionRequestAuthority::new(),
                },
                ProductCreationInitialExecution::AwaitingUserResponse,
            ),
            (
                ConvState::AwaitingTaskApproval {
                    task_file: "tasks/test.md".into(),
                    title: "test".into(),
                    priority: phoenix_core::task_source::Priority::P2,
                    plan: "test".into(),
                    reviewed_proposal: None,
                },
                ProductCreationInitialExecution::AwaitingTaskApproval,
            ),
        ] {
            db.update_conversation_state(&conversation, &state)
                .await
                .unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                expected
            );
        }
        db.update_conversation_state(&conversation, &ConvState::Idle)
            .await
            .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Completed
        );
        db.update_conversation_state(&conversation, &ConvState::LlmRequesting { attempt: 0 })
            .await
            .unwrap();
        db.update_conversation_state(
            &conversation,
            &ConvState::Error {
                message: "unrelated later turn".into(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                resets_at: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Completed
        );
    }

    #[tokio::test]
    async fn initial_objective_failure_is_not_creation_failure_or_later_turn_success() {
        let (db, request, conversation) = initial_execution_fixture(true).await;
        db.update_conversation_state(
            &conversation,
            &ConvState::Error {
                message: "initial failure".into(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                resets_at: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_product_creation_job(&request)
                .await
                .unwrap()
                .unwrap()
                .status,
            "published"
        );
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "initial failure".into(),
            }
        );
        db.update_conversation_state(&conversation, &ConvState::LlmRequesting { attempt: 0 })
            .await
            .unwrap();
        db.update_conversation_state(&conversation, &ConvState::Idle)
            .await
            .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "initial failure".into(),
            }
        );
    }

    #[tokio::test]
    async fn recorded_cancel_classifies_initial_receipt_before_watch_and_occurrence_consumption() {
        for watched in [false, true] {
            let (db, request, conversation) = initial_execution_fixture(watched).await;
            sqlx::query("INSERT INTO execution_cancel_observations(conversation_id) VALUES (?1)")
                .bind(&conversation)
                .execute(db.pool())
                .await
                .unwrap();
            db.update_conversation_state(
                &conversation,
                &ConvState::CancellingSubAgents {
                    pending: vec![],
                    completed_results: vec![],
                    cause: phoenix_core::domain::sm_event::CancelCause::UserRequested,
                    spawn_tool_id: None,

                    forced_tool_retirement:
                        phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
                },
            )
            .await
            .unwrap();
            let pending: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM execution_cancel_observations WHERE conversation_id = ?1),
                        (SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1)",
            )
            .bind(&conversation)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(pending, (1, 1));
            db.update_conversation_state(&conversation, &ConvState::Idle)
                .await
                .unwrap();
            let receipt: (String, Option<String>) = sqlx::query_as(
                "SELECT terminal_kind, failure_reason FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
            )
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(receipt, ("Cancelled".into(), None));
            let remaining: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM execution_cancel_observations WHERE conversation_id = ?1),
                        (SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1)",
            )
            .bind(&conversation)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(remaining, (0, 0));
            let events = db.pending_coordinator_watch_events(16).await.unwrap();
            assert_eq!(events.len(), usize::from(watched));
            if watched {
                assert_eq!(events[0].outcome.label(), "cancelled");
            }
            sqlx::query("DELETE FROM coordinator_watch_events WHERE source_transcript_id = ?1")
                .bind(&conversation)
                .execute(db.pool())
                .await
                .unwrap();
            db.update_conversation_state(&conversation, &ConvState::LlmRequesting { attempt: 1 })
                .await
                .unwrap();
            db.update_conversation_state(&conversation, &ConvState::Idle)
                .await
                .unwrap();
            db.delete_conversation(&conversation).await.unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                ProductCreationInitialExecution::Cancelled
            );
        }
    }

    #[tokio::test]
    async fn cancelled_initial_objective_is_retained_after_occurrence_consumption() {
        let (db, request, conversation) = initial_execution_fixture(false).await;
        db.update_conversation_state(
            &conversation,
            &ConvState::CreationCancelled {
                job_id: "cancelled-creation".into(),
            },
        )
        .await
        .unwrap();
        let receipt: (String, Option<String>) = sqlx::query_as(
            "SELECT terminal_kind, failure_reason FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(receipt, ("Cancelled".into(), None));
        let occurrence_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1",
        )
        .bind(&conversation)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(occurrence_count, 0);
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Cancelled
        );
        db.update_conversation_state(&conversation, &ConvState::LlmRequesting { attempt: 0 })
            .await
            .unwrap();
        db.update_conversation_state(&conversation, &ConvState::Idle)
            .await
            .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Cancelled
        );
    }

    #[tokio::test]
    async fn unwatched_terminal_receipt_survives_occurrence_consumption_and_file_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("initial-execution.sqlite");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let (db, request, conversation) = initial_execution_fixture_in(db, false, None).await;
        db.update_conversation_state(
            &conversation,
            &ConvState::Error {
                message: "original objective failed".into(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                resets_at: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "original objective failed".into(),
            }
        );
        db.pool().close().await;
        let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
        assert_eq!(
            reopened
                .product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "original objective failed".into(),
            }
        );
        let receipt_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(reopened.pool())
        .await
        .unwrap();
        assert_eq!(receipt_count, 1);
        let occurrence_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1",
        )
        .bind(&conversation)
        .fetch_one(reopened.pool())
        .await
        .unwrap();
        assert_eq!(occurrence_count, 0);
    }

    #[tokio::test]
    async fn unwatched_initial_objective_retains_exact_terminal_before_occurrence_consumption() {
        for (terminal, expected, reason) in [
            (
                ConvState::Idle,
                ProductCreationInitialExecution::Completed,
                None,
            ),
            (
                ConvState::Error {
                    message: "original objective failed".into(),
                    error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                    resets_at: None,
                },
                ProductCreationInitialExecution::Failed {
                    reason: "original objective failed".into(),
                },
                Some("original objective failed"),
            ),
        ] {
            let (db, request, conversation) = initial_execution_fixture(false).await;
            db.update_conversation_state(&conversation, &terminal)
                .await
                .unwrap();
            let receipt: (String, Option<String>) = sqlx::query_as(
                "SELECT terminal_kind, failure_reason FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
            )
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(
                receipt.0,
                if reason.is_some() {
                    "Failed"
                } else {
                    "Completed"
                }
            );
            assert_eq!(receipt.1.as_deref(), reason);
            let occurrences: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1",
            )
            .bind(&conversation)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(occurrences, 0);
            let watch_events: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM coordinator_watch_events WHERE source_transcript_id = ?1",
            )
            .bind(&conversation)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(watch_events, 0);
            db.update_conversation_state(&conversation, &ConvState::LlmRequesting { attempt: 0 })
                .await
                .unwrap();
            db.update_conversation_state(&conversation, &ConvState::Idle)
                .await
                .unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                expected
            );
            db.delete_conversation(&conversation).await.unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                expected
            );
        }
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(
            db.product_creation_initial_execution("unknown-request")
                .await
                .unwrap(),
            ProductCreationInitialExecution::Unavailable
        );
    }

    async fn assert_replay_conflicts(
        db: &Database,
        request: &str,
        changed_intents: &[ProductCreationIntent],
    ) {
        for changed in changed_intents {
            assert!(matches!(
                db.accept_product_creation(request, changed).await.unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
        }
    }

    async fn accept_and_fail_unwatched_turn(db: &Database, request: &str, conversation: &str) {
        use crate::workflow::{
            AcceptAuthoritativeTurn, PersistedConversationProjection,
            TerminalizeAuthoritativeTurnInput,
        };
        use phoenix_workflow::{
            AcceptedDisposition, ClientTurnKey, ConversationAuthority, PreparedTurn, Timestamp,
            TurnCommand, TurnOutcome,
        };

        let target = ConversationAuthority(conversation.to_owned());
        let payload = phoenix_core::domain::sm_event::PreparedDirectTurnPayload::from_parts(
                    phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
                        origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                        text: "unrelated accepted turn".into(),
                        images: Vec::new(),
                        files: Vec::new(),
                        message_id: "unrelated-turn-message".into(),
                        user_agent: None,
                        skill_invocation: None,
                        expansion_policy: phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::ExpandReferences,
                    },
                    phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
                        text: "unrelated accepted turn".into(),
                        llm_text: None,
                        images: Vec::new(),
                        files: Vec::new(),
                        user_agent: None,
                        skill_invocation: None,
                    },
                )
                .to_exact_bytes()
                .unwrap();
        let repo = db.workflow_repository();
        let accepted = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("captured-initial-execution").unwrap(),
                prepared: PreparedTurn::from_exact_payload(&target, payload),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(1),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .unwrap();
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("expected new authoritative turn");
        };
        repo.terminalize_authoritative_turn_with_occurrence(
            &TerminalizeAuthoritativeTurnInput {
                command: TurnCommand::Fail {
                    turn_id,
                    expected_generation: 0,
                    reason: "captured objective failure".into(),
                },
                projection: Some(PersistedConversationProjection {
                    state: ConvState::Error {
                        message: "captured objective failure".into(),
                        error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                        resets_at: None,
                    },
                    state_updated_at: phoenix_time::utc_now(),
                }),
                provider_replay_settlement:
                    phoenix_core::domain::provider_replay::ProviderReplaySettlement::Preserve,
            },
            Some(request),
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn captured_direct_turn_settlement_retains_unwatched_initial_outcome() {
        let (db, request, conversation) = initial_execution_fixture(false).await;
        accept_and_fail_unwatched_turn(&db, &request, &conversation).await;
        let receipt: (String, Option<String>) = sqlx::query_as(
            "SELECT terminal_kind, failure_reason FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let occurrence_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_execution_occurrences WHERE conversation_id = ?1",
        )
        .bind(&conversation)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(occurrence_count, 0);
        let watch_event_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM coordinator_watch_events WHERE source_transcript_id = ?1",
        )
        .bind(&conversation)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(watch_event_count, 0);
        assert_eq!(
            receipt,
            ("Failed".into(), Some("captured objective failure".into()))
        );
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "captured objective failure".into(),
            }
        );
        db.delete_conversation(&conversation).await.unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "captured objective failure".into(),
            }
        );
    }

    async fn assert_single_image_conflicts(
        db: &Database,
        request: &str,
        accepted: &ProductCreationIntent,
    ) {
        assert_replay_conflicts(
            db,
            request,
            &[
                ProductCreationIntent {
                    images: vec![],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![ProductCreationImage {
                        data: "different".into(),
                        ..accepted.images[0].clone()
                    }],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![ProductCreationImage {
                        media_type: "image/jpeg".into(),
                        ..accepted.images[0].clone()
                    }],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![accepted.images[0].clone(), accepted.images[0].clone()],
                    ..accepted.clone()
                },
            ],
        )
        .await;
    }

    async fn assert_two_image_conflicts(
        db: &Database,
        request: &str,
        accepted: &ProductCreationIntent,
    ) {
        assert_replay_conflicts(
            db,
            request,
            &[
                ProductCreationIntent {
                    images: vec![],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![accepted.images[0].clone()],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![accepted.images[1].clone(), accepted.images[0].clone()],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![
                        ProductCreationImage {
                            data: "changed-first".into(),
                            ..accepted.images[0].clone()
                        },
                        accepted.images[1].clone(),
                    ],
                    ..accepted.clone()
                },
                ProductCreationIntent {
                    images: vec![
                        ProductCreationImage {
                            media_type: "image/webp".into(),
                            ..accepted.images[0].clone()
                        },
                        accepted.images[1].clone(),
                    ],
                    ..accepted.clone()
                },
            ],
        )
        .await;
    }

    async fn assert_creation_survives_original_deletion(
        db: &Database,
        request: &str,
        original: &str,
        successor_id: &str,
        product_conversation_id: &ProductConversationId,
        job: &ProductCreationJobRecord,
    ) -> i64 {
        assert_eq!(
            db.get_conversation(successor_id).await.unwrap().id,
            successor_id
        );
        assert_eq!(product_conversation_id, &job.product_conversation_id);
        assert_eq!(
            db.product_creation_initial_execution(request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Failed {
                reason: "context exhausted".into(),
            }
        );
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let snapshot = db
            .read_product_creation_status_as_coordinator(&coordinator.id, request)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(snapshot.publication, Some(ProductCreationPublicationRead::Historical { conversation_id }) if conversation_id == original)
        );
        assert!(
            matches!(db.accept_product_creation(request, &job.intent.live_intent().unwrap()).await.unwrap(), ProductCreationAcceptOutcome::Replayed(retained) if retained.product_conversation_id == job.product_conversation_id && retained.published_conversation_id.as_deref() == Some(original))
        );
        assert_eq!(db.next_product_creation_deadline().await.unwrap(), None);
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_messages WHERE conversation_id=?1 AND message_id=?2",
        )
        .bind(successor_id)
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn creation_images_retire_only_after_final_product_transcript_deletion() {
        let (db, request, original) = initial_execution_fixture(false).await;
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        db.update_conversation_state(
            &original,
            &ConvState::ContextExhausted {
                summary: "continue ordinary product".into(),
            },
        )
        .await
        .unwrap();
        let crate::ContinueOutcome::Created(successor) =
            db.continue_conversation(&original).await.unwrap()
        else {
            panic!("expected ordinary successor");
        };
        let original_images: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT ordinal, media_type, data FROM product_creation_job_images WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(&request).fetch_all(db.pool()).await.unwrap();
        assert!(!original_images.is_empty());
        db.delete_conversation(&original).await.unwrap();
        let successor_inputs = assert_creation_survives_original_deletion(
            &db,
            &request,
            &original,
            &successor.id,
            &successor.product_conversation_id,
            &job,
        )
        .await;
        let retained_images: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT ordinal, media_type, data FROM product_creation_job_images WHERE request_id = ?1 ORDER BY ordinal",
        ).bind(&request).fetch_all(db.pool()).await.unwrap();
        assert_eq!(retained_images, original_images);
        assert!(matches!(
            db.get_product_creation_job(&request)
                .await
                .unwrap()
                .unwrap()
                .intent
                .images,
            StoredProductCreationImages::Live(_)
        ));
        let accepted = job.intent.live_intent().unwrap();
        db.delete_conversation(&successor.id).await.unwrap();
        let retired_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_job_images WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(retired_count, 0);
        let identity_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_image_replay_identity WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            usize::try_from(identity_count).unwrap(),
            original_images.len()
        );
        let retained = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &retained.intent.images,
            StoredProductCreationImages::Retired(_)
        ));
        assert!(retained.intent.live_intent().is_err());
        assert!(matches!(
            db.accept_product_creation(&request, &accepted)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        assert_single_image_conflicts(&db, &request, &accepted).await;
        assert_eq!(db.next_product_creation_deadline().await.unwrap(), None);
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .is_empty());
        assert_eq!(successor_inputs, 0);
    }

    #[tokio::test]
    async fn text_only_creation_final_deletion_replays_without_retired_images() {
        let (db, request, conversation) = initial_execution_fixture_in(
            Database::open_in_memory().await.unwrap(),
            false,
            Some(vec![]),
        )
        .await;
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        let accepted = job.intent.live_intent().unwrap();
        assert!(accepted.images.is_empty());
        db.update_conversation_state(&conversation, &ConvState::Idle)
            .await
            .unwrap();
        db.delete_conversation(&conversation).await.unwrap();

        let retained = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            retained.intent.images,
            StoredProductCreationImages::Live(vec![])
        );
        assert_eq!(retained.intent.live_intent().unwrap(), accepted);
        let retired_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_retired_images WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(retired_count, 0);
        let ProductCreationAcceptOutcome::Replayed(replayed) = db
            .accept_product_creation(&request, &accepted)
            .await
            .unwrap()
        else {
            panic!("expected historical text-only replay");
        };
        assert_eq!(
            replayed.product_conversation_id,
            job.product_conversation_id
        );
        assert_eq!(replayed.published_product_id, job.published_product_id);
        assert_eq!(
            replayed.published_conversation_id.as_deref(),
            Some(conversation.as_str())
        );
        assert_eq!(replayed.intent.live_intent().unwrap(), accepted);
        let mut changed = accepted.clone();
        changed.images.push(ProductCreationImage {
            media_type: "image/png".into(),
            data: "added-image".into(),
        });
        assert_replay_conflicts(&db, &request, &[changed]).await;
        assert_eq!(db.next_product_creation_deadline().await.unwrap(), None);
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Completed
        );
        let live_targets: (i64, i64, i64) = sqlx::query_as(
            "SELECT
             (SELECT COUNT(*) FROM product_conversations WHERE id = ?1),
             (SELECT COUNT(*) FROM conversations WHERE id = ?2),
             (SELECT COUNT(*) FROM steering_messages WHERE message_id = ?3)",
        )
        .bind(job.product_conversation_id.as_str())
        .bind(&conversation)
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(live_targets, (0, 0, 0));
    }

    #[tokio::test]
    async fn two_retired_creation_images_preserve_order_bytes_and_conflict_identity() {
        let images = vec![
            ProductCreationImage {
                media_type: "image/png".into(),
                data: "first-image-bytes".into(),
            },
            ProductCreationImage {
                media_type: "image/jpeg".into(),
                data: "second-image-bytes".into(),
            },
        ];
        let (db, request, original) = initial_execution_fixture_in(
            Database::open_in_memory().await.unwrap(),
            false,
            Some(images),
        )
        .await;
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        db.update_conversation_state(
            &original,
            &ConvState::ContextExhausted {
                summary: "continue ordinary product".into(),
            },
        )
        .await
        .unwrap();
        let crate::ContinueOutcome::Created(successor) =
            db.continue_conversation(&original).await.unwrap()
        else {
            panic!("expected ordinary successor");
        };
        db.delete_conversation(&original).await.unwrap();
        db.delete_conversation(&successor.id).await.unwrap();

        let retired_rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT ordinal, media_type, data_sha256 FROM product_creation_image_replay_identity WHERE request_id = ?1 ORDER BY ordinal",
        )
        .bind(&request)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            retired_rows,
            vec![
                (
                    0,
                    "image/png".into(),
                    "8134BF8B15730236857BC533E6FB018A7E3F20FC05CC8A1EC1DE70FFC66906F3".into()
                ),
                (
                    1,
                    "image/jpeg".into(),
                    "3B164D76A96163B96FB2AA5E4450A0E825B41C29D428796B57E496CB6CD7C48A".into()
                ),
            ]
        );
        let live_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM product_creation_job_images WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(live_count, 0);
        let retained = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            retained.intent.images,
            StoredProductCreationImages::Retired(_)
        ));
        let accepted = job.intent.live_intent().unwrap();
        assert!(matches!(
            db.accept_product_creation(&request, &accepted)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        assert_two_image_conflicts(&db, &request, &accepted).await;
    }

    #[tokio::test]
    async fn missing_live_creation_image_payload_is_not_treated_as_empty() {
        let (db, request, _) = initial_execution_fixture(false).await;
        sqlx::query("DELETE FROM product_creation_job_images WHERE request_id = ?1")
            .bind(&request)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db.get_product_creation_job(&request).await.is_err());
    }

    #[tokio::test]
    async fn legacy_watched_initial_failure_keeps_exact_reason_after_receipt_absence() {
        let (db, request, conversation) = initial_execution_fixture(true).await;
        db.update_conversation_state(
            &conversation,
            &ConvState::Error {
                message: "legacy objective diagnostic".into(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                resets_at: None,
            },
        )
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM product_creation_initial_execution_receipts WHERE request_id = ?1",
        )
        .bind(&request)
        .execute(db.pool())
        .await
        .unwrap();
        let expected = ProductCreationInitialExecution::Failed {
            reason: "legacy objective diagnostic".into(),
        };
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            expected
        );
        db.delete_conversation(&conversation).await.unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            expected
        );
    }

    #[tokio::test]
    async fn creation_history_keeps_exact_terminal_evidence_after_target_deletion() {
        for (terminal, expected) in [
            (ConvState::Idle, ProductCreationInitialExecution::Completed),
            (
                ConvState::Error {
                    message: "initial failure".into(),
                    error_kind: phoenix_core::domain::db_schema::ErrorKind::InvalidRequest,
                    resets_at: None,
                },
                ProductCreationInitialExecution::Failed {
                    reason: "initial failure".into(),
                },
            ),
        ] {
            let (db, request, conversation) = initial_execution_fixture(true).await;
            db.update_conversation_state(&conversation, &terminal)
                .await
                .unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                expected
            );
            db.delete_conversation(&conversation).await.unwrap();
            assert_eq!(
                db.product_creation_initial_execution(&request)
                    .await
                    .unwrap(),
                expected
            );
        }
        let (db, request, conversation) = initial_execution_fixture(false).await;
        db.delete_conversation(&conversation).await.unwrap();
        assert_eq!(
            db.product_creation_initial_execution(&request)
                .await
                .unwrap(),
            ProductCreationInitialExecution::Unavailable
        );
    }

    fn delivery_entry(
        delivery: &ClaimedProductCreationJob,
    ) -> phoenix_core::domain::sm_event::SteerEntry {
        phoenix_core::domain::sm_event::SteerEntry {
            text: delivery.job.intent.objective.clone(),
            origin: delivery.job.intent.origin.input_origin(),
            message_id: delivery.job.request_id.clone(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            user_agent: None,
            skill_invocation: None,
        }
    }

    #[tokio::test]
    async fn delivery_sink_rejects_every_stale_claim_and_ordinary_bypass_without_side_effects() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "sink-fence").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        let entry = delivery_entry(&delivery);
        for field in 0..5 {
            let mut stale = delivery.clone();
            match field {
                0 => stale.claim.generation += 1,
                1 => stale.claim.worker_id.push_str("-wrong"),
                2 => stale.claim.token.push_str("-wrong"),
                3 => stale.job.request_id.push_str("-wrong"),
                _ => stale.job.published_conversation_id = Some("wrong".to_string()),
            }
            assert!(matches!(
                db.append_product_creation_steering_entry(&stale, &entry, "fp")
                    .await,
                Err(DbError::ProductCreationClaimLost)
            ));
        }
        assert!(matches!(
            db.append_steering_entry(conversation_id, &entry, "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        let mut unrelated_entry = entry.clone();
        unrelated_entry.message_id = "ordinary-message-cannot-bypass-staging".to_string();
        assert!(matches!(
            db.append_steering_entry(conversation_id, &unrelated_entry, "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(matches!(
            db.append_product_creation_steering_entry(&delivery, &unrelated_entry, "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(matches!(
            db.update_steering_queue(conversation_id, std::slice::from_ref(&entry))
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(matches!(
            db.update_steering_queue(conversation_id, std::slice::from_ref(&unrelated_entry))
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        sqlx::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros = ?1 WHERE request_id = ?2")
            .bind(phoenix_time::utc_now().timestamp_micros()).bind(&delivery.job.request_id)
            .execute(db.pool()).await.unwrap();
        assert!(matches!(
            db.append_product_creation_steering_entry(&delivery, &entry, "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(db
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, &entry.message_id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn cancellation_before_delivery_fences_sink_and_renewal_then_removes_staged_aggregate() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "cancel-before-sink").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        let scope_id = db
            .get_conversation(conversation_id)
            .await
            .unwrap()
            .attached_work_scope_id
            .unwrap();
        seed_staged_dependents(&db, conversation_id).await;
        assert_staged_dependents(&db, conversation_id, 1).await;
        assert!(db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let cancelling = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelling.status, "cancelling");
        assert!(cancelling.published_product_id.is_none());
        assert!(cancelling.published_conversation_id.is_none());
        assert_eq!(cancelling.claim_generation, delivery.claim.generation + 1);
        assert!(db.get_conversation(conversation_id).await.unwrap().archived);
        assert_staged_dependents(&db, conversation_id, 1).await;
        assert!(db
            .list_ordinary_product_conversation_projections(
                crate::ProductConversationListScope::All
            )
            .await
            .unwrap()
            .is_empty());
        for reference in [
            delivery.job.product_conversation_id.as_str(),
            conversation_id,
        ] {
            assert!(matches!(
                db.resolve_ordinary_product_conversation(reference).await,
                Err(DbError::ConversationNotFound(_))
            ));
            assert!(matches!(
                db.read_ordinary_product_conversation_snapshot(reference, None, 10)
                    .await,
                Err(DbError::ConversationNotFound(_))
            ));
        }
        assert!(matches!(
            db.get_ordinary_product_conversation(&delivery.job.product_conversation_id)
                .await,
            Err(DbError::ConversationNotFound(_))
        ));
        let mut ordinary_entry = delivery_entry(&delivery);
        ordinary_entry.message_id = "cancelled-aggregate-cannot-accept".to_string();
        assert!(matches!(
            db.append_steering_entry(conversation_id, &ordinary_entry, "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(matches!(
            db.update_steering_queue(conversation_id, &[ordinary_entry])
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(matches!(
            db.append_product_creation_steering_entry(&delivery, &delivery_entry(&delivery), "fp")
                .await,
            Err(DbError::ProductCreationClaimLost)
        ));
        assert!(!db
            .renew_product_creation_claim(
                &delivery.job.request_id,
                &delivery.claim,
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30)
            )
            .await
            .unwrap());
        assert!(db
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, &delivery.job.request_id)
            .await
            .unwrap()
            .is_none());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "cleanup-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .unwrap());
        let job = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "cancelled");
        assert!(job.published_product_id.is_none());
        assert!(job.published_conversation_id.is_none());
        let remnants: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM conversations WHERE id = ?1),
             (SELECT COUNT(*) FROM product_conversations WHERE id = ?2),
             (SELECT COUNT(*) FROM work_scopes WHERE id = ?3),
             (SELECT COUNT(*) FROM product_conversation_work_scopes
                 WHERE product_conversation_id = ?2 OR work_scope_id = ?3)",
        )
        .bind(conversation_id)
        .bind(delivery.job.product_conversation_id.as_str())
        .bind(scope_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(remnants, (0, 0, 0, 0));
        assert_staged_dependents(&db, conversation_id, 0).await;
    }

    #[tokio::test]
    async fn deleting_a_cancelled_staged_creation_removes_the_hidden_aggregate_too() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "cancel-then-delete").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        let scope_id = db
            .get_conversation(conversation_id)
            .await
            .unwrap()
            .attached_work_scope_id
            .unwrap();
        seed_staged_dependents(&db, conversation_id).await;
        assert!(db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        assert!(db
            .request_product_creation_deletion(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.status, "deletion_pending");
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .unwrap());
        assert!(db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .is_none());
        let remnants: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM conversations WHERE id = ?1),
             (SELECT COUNT(*) FROM product_conversations WHERE id = ?2),
             (SELECT COUNT(*) FROM work_scopes WHERE id = ?3)",
        )
        .bind(conversation_id)
        .bind(delivery.job.product_conversation_id.as_str())
        .bind(scope_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(remnants, (0, 0, 0));
        assert_staged_dependents(&db, conversation_id, 0).await;
    }

    #[tokio::test]
    async fn staged_cancellation_rejects_mismatched_root_and_any_steering_receipt() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "cancel-mismatch").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        sqlx::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(!db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        sqlx::query("UPDATE conversations SET archived = 1 WHERE id = ?1")
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();
        let wrong_product = ProductConversationId::new();
        sqlx::query(
            "INSERT INTO product_conversations (id, kind, ordinary_lifecycle)
            VALUES (?1, 'ordinary', 'open')",
        )
        .bind(wrong_product.as_str())
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs SET published_product_id = ?1 WHERE request_id = ?2",
        )
        .bind(wrong_product.as_str())
        .bind(&delivery.job.request_id)
        .execute(db.pool())
        .await
        .unwrap();
        assert!(!db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        sqlx::query(
            "UPDATE product_creation_jobs SET published_product_id = ?1 WHERE request_id = ?2",
        )
        .bind(delivery.job.product_conversation_id.as_str())
        .bind(&delivery.job.request_id)
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO steering_acceptance_receipts (conversation_id, message_id, request_fingerprint)
            VALUES (?1, 'not-the-creation-request', 'fp')")
            .bind(conversation_id).execute(db.pool()).await.unwrap();
        assert!(!db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let unchanged = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.status, "delivery_pending");
        assert_eq!(unchanged.claim_generation, delivery.claim.generation);
        assert_eq!(
            unchanged.published_product_id,
            delivery.job.published_product_id
        );
        assert_eq!(
            unchanged.published_conversation_id,
            delivery.job.published_conversation_id
        );
    }

    #[tokio::test]
    async fn staged_failure_and_cancelled_cleanup_ambiguity_fit_existing_constraints() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "staged-failure").await;
        sqlx::query(
            "UPDATE product_creation_jobs SET delivery_attempt_count = ?1 WHERE request_id = ?2",
        )
        .bind(PRODUCT_CREATION_MAX_DELIVERY_ATTEMPTS)
        .bind(&delivery.job.request_id)
        .execute(db.pool())
        .await
        .unwrap();
        assert!(db
            .schedule_product_creation_delivery_retry(
                &delivery.job.request_id,
                &delivery.claim,
                "injected delivery failure",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let failed = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.status, "delivery_failed");
        assert_eq!(
            failed.published_product_id,
            delivery.job.published_product_id
        );
        assert_eq!(
            failed.published_conversation_id,
            delivery.job.published_conversation_id
        );
        assert!(db
            .list_ordinary_product_conversation_projections(
                crate::ProductConversationListScope::All
            )
            .await
            .unwrap()
            .is_empty());

        let delivery = staged_delivery(&db, "staged-ambiguity").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        assert!(db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .mark_claimed_product_creation_cleanup_ambiguous(
                &cleanup,
                "ownership conflict",
                phoenix_time::utc_now()
            )
            .await
            .unwrap());
        let ambiguous = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ambiguous.status, "cleanup_ambiguous");
        assert!(ambiguous.published_product_id.is_none());
        assert!(ambiguous.published_conversation_id.is_none());
        assert!(db.get_conversation(conversation_id).await.unwrap().archived);
        assert!(db
            .list_ordinary_product_conversation_projections(
                crate::ProductConversationListScope::All
            )
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn delivery_sink_rolls_back_when_claim_expires_during_append() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "sink-expiry-during-append").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        let entry = delivery_entry(&delivery);
        db.test_set_product_creation_now(delivery.claim.lease_until - chrono::Duration::seconds(1));
        let result = db
            .append_product_creation_steering_entry_inner(&delivery, &entry, "fp", || {
                db.test_set_product_creation_now(delivery.claim.lease_until);
            })
            .await;
        assert!(matches!(result, Err(DbError::ProductCreationClaimLost)));
        assert!(db
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, &delivery.job.request_id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn failed_enqueue_rolls_back_receipt_so_cancellation_can_still_win() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "sink-rollback").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_creation_enqueue BEFORE INSERT ON steering_messages
            BEGIN SELECT RAISE(ABORT, 'injected enqueue failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(matches!(
            db.append_product_creation_steering_entry(&delivery, &delivery_entry(&delivery), "fp")
                .await,
            Err(DbError::Sqlx(_))
        ));
        assert!(db
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .get_steering_acceptance_fingerprint(conversation_id, &delivery.job.request_id)
            .await
            .unwrap()
            .is_none());
        assert!(db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job(&delivery.job.request_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelling"
        );
    }

    #[tokio::test]
    async fn delivery_receipt_defeats_cancellation_even_after_queue_drain() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "sink-before-cancel").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        assert_eq!(
            db.append_product_creation_steering_entry(&delivery, &delivery_entry(&delivery), "fp")
                .await
                .unwrap(),
            0
        );
        assert!(db
            .remove_steering_entry(conversation_id, &delivery.job.request_id)
            .await
            .unwrap());
        assert!(!db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job(&delivery.job.request_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            "delivery_pending"
        );
    }

    #[tokio::test]
    async fn delivery_begin_classifies_real_sqlite_busy_but_not_other_errors() {
        use sqlx::Connection;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("busy.sqlite");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(std::time::Duration::from_millis(1));
        let mut writer = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let mut peer = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut writer)
            .await
            .unwrap();
        let busy = sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut peer)
            .await
            .unwrap_err();
        assert!(matches!(
            classify_delivery_begin_error(busy),
            DbError::ProductCreationDeliveryBeginBusy
        ));
        let invalid = sqlx::query("this is not sql")
            .execute(&mut peer)
            .await
            .unwrap_err();
        assert!(matches!(
            classify_delivery_begin_error(invalid),
            DbError::Sqlx(_)
        ));
        sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
    }

    #[tokio::test]
    async fn file_backed_cancellation_and_sink_have_exactly_one_winner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("delivery-race.db")
            .to_string_lossy()
            .to_string();
        let db = Database::open_migrated_for_test(&path).await.unwrap();
        let peer = Database::open(&path).await.unwrap();
        for index in 0..4 {
            let request_id = format!("sink-race-{index}");
            let delivery = staged_delivery(&db, &request_id).await;
            let entry = delivery_entry(&delivery);
            let (cancelled, enqueued) = tokio::join!(
                peer.cancel_product_creation(&request_id, phoenix_time::utc_now()),
                db.append_product_creation_steering_entry(&delivery, &entry, "fp"),
            );
            let cancelled = cancelled.unwrap();
            match enqueued {
                Ok(0) => assert!(!cancelled),
                Err(DbError::ProductCreationClaimLost) => assert!(cancelled),
                other => panic!("unexpected sink race outcome: {other:?}"),
            }
            let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
            assert_eq!(
                db.get_steering_queue(conversation_id).await.unwrap().len(),
                usize::from(!cancelled)
            );
            assert_eq!(
                db.get_steering_acceptance_fingerprint(conversation_id, &request_id)
                    .await
                    .unwrap()
                    .is_some(),
                !cancelled
            );
            let job = db
                .get_product_creation_job(&request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.published_product_id.is_none(), cancelled);
            assert_eq!(job.published_conversation_id.is_none(), cancelled);
        }
    }

    #[tokio::test]
    async fn staged_reserved_identity_is_unreadable_until_delivery_completes() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "hidden-staged").await;
        let product_id = &delivery.job.product_conversation_id;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        seed_staged_dependents(&db, conversation_id).await;
        assert!(db
            .list_archived_conversations()
            .await
            .unwrap()
            .iter()
            .all(|row| row.id != conversation_id));
        assert!(!db
            .list_conversation_search_ids()
            .await
            .unwrap()
            .contains(&conversation_id.to_string()));
        assert!(!db
            .get_conversation_search_metadata(&[conversation_id.to_string()])
            .await
            .unwrap()
            .contains_key(conversation_id));
        for reference in [product_id.as_str(), conversation_id] {
            assert!(matches!(
                db.resolve_ordinary_product_conversation(reference).await,
                Err(DbError::ConversationNotFound(_))
            ));
            assert!(matches!(
                db.read_ordinary_product_conversation_snapshot(reference, None, 10)
                    .await,
                Err(DbError::ConversationNotFound(_))
            ));
        }
        assert!(matches!(
            db.get_ordinary_product_conversation(product_id).await,
            Err(DbError::ConversationNotFound(_))
        ));
        let fingerprint = format!("product-create:{}", delivery.job.request_id);
        db.append_product_creation_steering_entry(
            &delivery,
            &delivery_entry(&delivery),
            &fingerprint,
        )
        .await
        .unwrap();
        assert!(db
            .complete_product_creation_delivery(
                &delivery.job.request_id,
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact(fingerprint),
                &delivery.job.intent.live_intent().unwrap()
            )
            .await
            .unwrap());
        assert!(db
            .resolve_ordinary_product_conversation(product_id.as_str())
            .await
            .is_ok());
        assert!(db
            .get_ordinary_product_conversation(product_id)
            .await
            .is_ok());
        assert!(db
            .read_ordinary_product_conversation_snapshot(product_id.as_str(), None, 10)
            .await
            .is_ok());
        assert!(db
            .list_conversation_search_ids()
            .await
            .unwrap()
            .contains(&conversation_id.to_string()));
        assert!(db
            .get_conversation_search_metadata(&[conversation_id.to_string()])
            .await
            .unwrap()
            .contains_key(conversation_id));
    }

    #[tokio::test]
    async fn staged_cancellation_cleanup_fails_closed_and_rolls_back_partial_deletion() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "cleanup-rollback").await;
        let conversation_id = delivery.job.published_conversation_id.as_deref().unwrap();
        seed_staged_dependents(&db, conversation_id).await;
        assert!(db
            .cancel_product_creation(&delivery.job.request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let mut mismatched = cleanup.clone();
        mismatched.job.published_conversation_id = Some("another-conversation".to_string());
        assert!(db
            .finish_product_creation_cleanup(&mismatched, phoenix_time::utc_now())
            .await
            .is_err());
        mismatched = cleanup.clone();
        mismatched.job.product_conversation_id = ProductConversationId::new();
        assert!(db
            .finish_product_creation_cleanup(&mismatched, phoenix_time::utc_now())
            .await
            .is_err());
        sqlx::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .is_err());
        sqlx::query("UPDATE conversations SET archived = 1 WHERE id = ?1")
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO steering_acceptance_receipts (conversation_id, message_id, request_fingerprint)
            VALUES (?1, ?2, 'fp')").bind(conversation_id).bind(&delivery.job.request_id)
            .execute(db.pool()).await.unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .is_err());
        sqlx::query("DELETE FROM steering_acceptance_receipts WHERE conversation_id = ?1")
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse_staged_scope_delete BEFORE DELETE ON work_scopes
            BEGIN SELECT RAISE(ABORT, 'injected cleanup failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .is_err());
        let pending = db
            .get_product_creation_job(&delivery.job.request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.status, "cancelling");
        assert!(pending.published_product_id.is_none());
        assert!(pending.published_conversation_id.is_none());
        assert!(db.get_conversation(conversation_id).await.unwrap().archived);
        assert_staged_dependents(&db, conversation_id, 1).await;
        sqlx::query("DROP TRIGGER refuse_staged_scope_delete")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, phoenix_time::utc_now())
            .await
            .unwrap());
        assert_staged_dependents(&db, conversation_id, 0).await;
    }

    async fn assert_project_direct_refused(
        db: &Database,
        direct: &ProductCreationIntent,
        capture: &crate::project_root_observation::ValidatedProjectCapture,
    ) {
        assert!(matches!(
            db.accept_project_member("direct-refused", "p", direct, Some(capture))
                .await,
            Err(DbError::ProductCreationIntentInvalid(_))
        ));
        assert!(db
            .load_product_creation_job("direct-refused")
            .await
            .unwrap()
            .is_none());
        let project_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_projects WHERE request_id = 'direct-refused'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(project_rows, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn damaged_legacy_reservation_allows_unrelated_ordinary_and_project_inputs() {
        for dangling in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            let root = tempfile::tempdir().unwrap();
            let checkout = root.path().join("checkout");
            let git = root.path().join("git");
            std::fs::create_dir(&git).unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q"])
                .arg(&git)
                .status()
                .unwrap()
                .success());
            if dangling {
                std::os::unix::fs::symlink(root.path().join("missing"), &checkout).unwrap();
            } else {
                std::fs::write(&checkout, b"evidence").unwrap();
            }
            db.create_conversation("damaged-conv", "legacy", "/tmp", true, None, Some("gpt-5"))
                .await
                .unwrap();
            sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at) VALUES ('damaged-job', 'damaged-conv', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't')").execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('damaged-res', 'damaged-job', 1, '/tmp', ?1, 'cleanup_required', 't', 't')").bind(checkout.to_str().unwrap()).execute(db.pool()).await.unwrap();
            assert!(matches!(
                db.accept_product_creation("unrelated", &intent(git.to_str().unwrap(), "ordinary"))
                    .await
                    .unwrap(),
                ProductCreationAcceptOutcome::Accepted(_)
            ));
            assert!(db
                .accept_product_creation("overlap", &intent(checkout.to_str().unwrap(), "overlap"))
                .await
                .is_err());
            sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('damaged-project', 'Project', 0)").execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('damaged-project', 0, 'git_checkout', ?1)").bind(git.to_str().unwrap()).execute(db.pool()).await.unwrap();
            let shared = root.path().join("shared");
            std::fs::create_dir(&shared).unwrap();
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('damaged-project', 1, 'directory', ?1)").bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
            let project = db
                .get_project_blueprint("damaged-project")
                .await
                .unwrap()
                .unwrap();
            let capture =
                crate::project_root_observation::validate_project_capture(&project).unwrap();
            let mut direct = intent(git.to_str().unwrap(), "project");
            direct.workspace = ProductCreationWorkspace::UseThisCheckout;
            let result = db
                .accept_private_direct_project_classified(
                    "unrelated-project",
                    "damaged-project",
                    Some(&capture),
                    |_| Ok(direct.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap();
            assert!(matches!(result, ProductCreationAcceptOutcome::Accepted(_)));
            let (tx, conflict) = input_custody::reservation_preflight(db.pool(), |snapshot| {
                snapshot.conflicts("", &[git.as_path()])
            })
            .await
            .unwrap();
            assert!(!conflict.unwrap());
            tx.rollback().await.unwrap();
            let status: String = sqlx::query_scalar("SELECT status FROM conversation_creation_resource_reservations WHERE id = 'damaged-res'").fetch_one(db.pool()).await.unwrap();
            assert_eq!(status, "cleanup_required");
            assert!(std::fs::symlink_metadata(&checkout).is_ok());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_winner_resolves_omitted_choice_and_rejects_explicit_conflict() {
        for explicit in [false, true] {
            let db = std::sync::Arc::new(Database::open_in_memory().await.unwrap());
            let root = tempfile::tempdir().unwrap();
            let cwd = root.path().to_str().unwrap().to_string();
            let winner_db = db.clone();
            let winner_cwd = cwd.clone();
            let (start_tx, start_rx) = tokio::sync::oneshot::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let winner = tokio::spawn(async move {
                start_rx.await.unwrap();
                let mut winning = intent(&winner_cwd, "winner");
                winning.llm_language = phoenix_core::llm_language::LlmLanguage::Caveman;
                winner_db
                    .accept_product_creation("race-choice", &winning)
                    .await
                    .unwrap();
                done_tx.send(()).unwrap();
            });
            let mut start = Some(start_tx);
            let result = db
                .accept_product_creation_resolved("race-choice", None, |resolution| {
                    let language = match resolution {
                        ProductCreationResolution::New {
                            default_llm_language,
                        } => {
                            start.take().unwrap().send(()).unwrap();
                            done_rx.recv().unwrap();
                            default_llm_language
                        }
                        ProductCreationResolution::Existing(existing) if !explicit => {
                            existing.intent.llm_language
                        }
                        ProductCreationResolution::Existing(_) => {
                            phoenix_core::llm_language::LlmLanguage::PhoenixNative
                        }
                    };
                    let mut candidate = intent(&cwd, "winner");
                    candidate.llm_language = language;
                    Ok(candidate)
                })
                .await
                .unwrap();
            winner.await.unwrap();
            if explicit {
                assert!(matches!(result, ProductCreationAcceptOutcome::Conflict));
            } else {
                assert!(matches!(result, ProductCreationAcceptOutcome::Replayed(_)));
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn legacy_cleanup_reservation_blocks_new_input_and_checks_old_reference() {
        let db = Database::open_in_memory().await.unwrap();
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        std::fs::create_dir(&target).unwrap();
        let target = target.to_str().unwrap();
        db.accept_product_creation("existing-input", &intent(target, "existing"))
            .await
            .unwrap();
        db.create_conversation("legacy-conv", "legacy", "/tmp", true, None, Some("gpt-5"))
            .await
            .unwrap();
        let lease_until = phoenix_time::utc_now() + chrono::Duration::minutes(5);
        sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at, cleanup_worker_id, cleanup_token, cleanup_lease_until) VALUES ('legacy', 'legacy-conv', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't', 'worker', 'token', ?1)")
            .bind(lease_until.to_rfc3339()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('legacy-res', 'legacy', 1, '/tmp', ?1, 'cleanup_required', 't', 't')")
            .bind(target).execute(db.pool()).await.unwrap();
        let cleanup = crate::CreationCleanupJob {
            job_id: "legacy".into(),
            conversation_id: "legacy-conv".into(),
            intent: crate::ConversationCreationIntent {
                access_plan: None,
                cwd: "/tmp".into(),
                model: None,
                effort: None,
                text: "test".into(),
                expansion_preflighted: false,
                llm_text: None,
                skill_invocation: None,
                message_id: "message".into(),
                images: vec![],
                files: vec![],
                mode: None,
                base_branch: None,
                checkout_ref: None,
                seed_parent_id: None,
                seed_label: None,
                approved_task: None,
            },
            status: "cancelling".into(),
            generation: 1,
            worker_id: "worker".into(),
            token: "token".into(),
            lease_until,
            reservations: vec![],
        };
        assert!(db
            .admit_legacy_creation_cleanup(&cleanup, "legacy-res", "/tmp", target, "effect")
            .await
            .is_err());
        assert!(db
            .accept_product_creation("new-input", &intent(target, "new"))
            .await
            .is_err());
        assert!(db
            .load_product_creation_job("new-input")
            .await
            .unwrap()
            .is_none());
        sqlx::query("UPDATE product_creation_jobs SET status = 'failed' WHERE request_id = 'existing-input'")
            .execute(db.pool()).await.unwrap();
        let mut stale = cleanup.clone();
        stale.token = "old-token".into();
        assert!(!db
            .admit_legacy_creation_cleanup(&stale, "legacy-res", "/tmp", target, "effect")
            .await
            .unwrap());
        assert!(db
            .admit_legacy_creation_cleanup(&cleanup, "legacy-res", "/tmp", target, "effect")
            .await
            .unwrap());
        assert!(matches!(
            db.release_creation_resource(&cleanup, "legacy-res", phoenix_time::utc_now())
                .await
                .unwrap(),
            crate::CreationCasOutcome::ClaimLost
        ));
        sqlx::query("INSERT INTO app_settings (key, value) VALUES ('cleanup-progress', 'ok')")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .accept_product_creation("blocked-during-effect", &intent(target, "new"))
            .await
            .is_err());
        sqlx::query(
            "UPDATE conversation_creation_jobs SET cleanup_lease_until = ?1 WHERE id = 'legacy'",
        )
        .bind((phoenix_time::utc_now() - chrono::Duration::seconds(1)).to_rfc3339())
        .execute(db.pool())
        .await
        .unwrap();
        assert!(db
            .claim_next_conversation_creation_cleanup(
                "replacement",
                "replacement-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(1)
            )
            .await
            .unwrap()
            .is_none());
        assert!(!db
            .admit_legacy_creation_cleanup(&cleanup, "legacy-res", "/tmp", target, "other-effect")
            .await
            .unwrap());
        assert!(!db
            .settle_legacy_creation_cleanup(&stale, "legacy-res", "effect")
            .await
            .unwrap());
        assert!(!db
            .settle_legacy_creation_cleanup(&cleanup, "legacy-res", "wrong-effect")
            .await
            .unwrap());
        std::fs::remove_dir_all(target).unwrap();
        assert!(!std::path::Path::new(target).exists());
        assert!(db
            .settle_legacy_creation_cleanup(&cleanup, "legacy-res", "effect")
            .await
            .unwrap());
        assert!(!db
            .settle_legacy_creation_cleanup(&cleanup, "legacy-res", "effect")
            .await
            .unwrap());
    }

    async fn assert_project_direct_retry_conflicts(db: &Database, direct: &ProductCreationIntent) {
        assert!(matches!(
            db.accept_project_member("accepted", "p", direct, None)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn custody_preflight_rechecks_competing_reference_and_reservation_without_writer_lock() {
        for change_reference in [true, false] {
            let db = Database::open_in_memory().await.unwrap();
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("workspace");
            let target_text = target.to_str().unwrap().to_string();
            let owner_path = root.path().join("owner");
            db.accept_product_creation(
                "custody-owner",
                &intent(owner_path.to_str().unwrap(), "owner"),
            )
            .await
            .unwrap();
            let now = phoenix_time::utc_now();
            let claim = db
                .claim_product_creation(
                    "custody-owner",
                    "worker",
                    "token",
                    now,
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .unwrap()
                .claim;
            let (start_tx, start_rx) = tokio::sync::oneshot::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let other = db.clone();
            let competing_target = target_text.clone();
            let writer = tokio::spawn(async move {
                start_rx.await.unwrap();
                if change_reference {
                    other
                        .accept_product_creation(
                            "competing-reference",
                            &intent(&competing_target, "other"),
                        )
                        .await
                        .unwrap();
                } else {
                    assert!(other
                        .reserve_product_creation_resource(
                            "competing-reservation",
                            "custody-owner",
                            &claim,
                            "/repo",
                            &competing_target,
                            now,
                        )
                        .await
                        .unwrap());
                }
                done_tx.send(()).unwrap();
            });
            let mut start = Some(start_tx);
            let mut attempts = 0;
            let (tx, conflict) =
                input_custody::custody_preflight(db.pool(), |references, reservations| {
                    attempts += 1;
                    if let Some(start) = start.take() {
                        start.send(()).unwrap();
                        done_rx
                            .recv_timeout(std::time::Duration::from_secs(60))
                            .expect("independent writer must complete while validation is paused");
                    }
                    Ok(references.conflicts("new-request", &target)?
                        || reservations.target_conflicts("new-request", &target)?)
                })
                .await
                .unwrap();
            assert_eq!(attempts, 2);
            assert!(conflict.unwrap());
            tx.rollback().await.unwrap();
            writer.await.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reservation_preflight_refreshes_after_full_reserve_release_delete() {
        let db = Database::open_in_memory().await.unwrap();
        let owner = intent("/custody-aba", "owner");
        db.accept_product_creation("aba-owner", &owner)
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_product_creation(
                "aba-owner",
                "worker",
                "token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let concurrent_db = db.clone();
        let task = tokio::spawn(async move {
            started_rx.await.unwrap();
            assert!(concurrent_db
                .reserve_product_creation_resource(
                    "aba-reservation",
                    "aba-owner",
                    &claim.claim,
                    "/repo",
                    "/custody-aba",
                    now
                )
                .await
                .unwrap());
            sqlx::query("UPDATE product_creation_resource_reservations SET status = 'released' WHERE id = 'aba-reservation'").execute(concurrent_db.pool()).await.unwrap();
            sqlx::query(
                "DELETE FROM product_creation_resource_reservations WHERE id = 'aba-reservation'",
            )
            .execute(concurrent_db.pool())
            .await
            .unwrap();
            done_tx.send(()).unwrap();
        });
        let mut started = Some(started_tx);
        let mut attempts = 0;
        let (tx, result) = input_custody::reservation_preflight(db.pool(), |_| {
            attempts += 1;
            if let Some(started) = started.take() {
                started.send(()).unwrap();
                done_rx.recv().unwrap();
            }
            Ok(false)
        })
        .await
        .unwrap();
        assert!(!result.unwrap());
        assert_eq!(attempts, 2);
        tx.rollback().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unrelated_reservation_during_preflight_refreshes_without_conflict() {
        let db = Database::open_in_memory().await.unwrap();
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("unrelated-owner");
        let input = root.path().join("shared-input");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&input).unwrap();
        db.accept_product_creation("unrelated-owner", &intent("/owner", "owner"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_product_creation(
                "unrelated-owner",
                "worker",
                "token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let other = db.clone();
        let resource = target.to_string_lossy().into_owned();
        let task = tokio::spawn(async move {
            started_rx.await.unwrap();
            assert!(other
                .reserve_product_creation_resource(
                    "unrelated-resource",
                    "unrelated-owner",
                    &claim.claim,
                    &resource,
                    &resource,
                    now
                )
                .await
                .unwrap());
            done_tx.send(()).unwrap();
        });
        let mut started = Some(started_tx);
        let mut attempts = 0;
        let (tx, result) = input_custody::reservation_preflight(db.pool(), |snapshot| {
            attempts += 1;
            if let Some(started) = started.take() {
                started.send(()).unwrap();
                done_rx.recv().unwrap();
            }
            snapshot.conflicts("another-request", &[input.as_path()])
        })
        .await
        .unwrap();
        assert!(!result.unwrap());
        assert_eq!(attempts, 2);
        tx.rollback().await.unwrap();
        task.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sustained_reservation_churn_returns_transient_without_effect() {
        let db = Database::open_in_memory().await.unwrap();
        let (request_tx, mut request_rx) = tokio::sync::mpsc::unbounded_channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let other = db.clone();
        let task = tokio::spawn(async move {
            while phoenix_time::timer::timeout(
                std::time::Duration::from_secs(60),
                request_rx.recv(),
            )
            .await
            .expect("contention test request channel must make progress")
            .is_some()
            {
                sqlx::query("UPDATE product_creation_custody_epoch SET reservation_events = reservation_events + 1 WHERE singleton = 1")
                    .execute(other.pool()).await.unwrap();
                done_tx.send(()).unwrap();
            }
        });
        let result = input_custody::reservation_preflight(db.pool(), |_| {
            request_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            Ok(false)
        })
        .await;
        assert!(matches!(
            result,
            Err(crate::DbError::CreationCustodyContended)
        ));
        drop(request_tx);
        task.await.unwrap();
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn legacy_project_capture_upgrade_preserves_unknown_root_count() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("project-capture-upgrade.db");
        let path = path.to_str().unwrap();
        let db = Database::open_prefix_for_test(path, 233).await.unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('legacy-project', 'Legacy', 0);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros) VALUES ('legacy-job', 'legacy-product', 'legacy-project', '', 'phoenix-native', 'accepted', 0, 0);
            INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('legacy-job', 'legacy-project', 'direct');
            INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path) VALUES ('legacy-job', 0, 'directory', '/legacy-root', '/legacy-root');")
            .execute(db.pool()).await.unwrap();
        db.pool().close().await;
        drop(db);
        let db = Database::open(path).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        let (count, marker): (Option<i64>, i64) = sqlx::query_as("SELECT p.expected_root_count, j.project_capture_required FROM product_creation_projects p JOIN product_creation_jobs j ON j.request_id = p.request_id WHERE p.request_id = 'legacy-job'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!((count, marker), (None, 1));
        let mut connection = db.pool().acquire().await.unwrap();
        assert!(matches!(
            input_custody::ReferenceSnapshot::read(&mut connection).await,
            Err(DbError::Serialization(_))
        ));
        assert!(sqlx::query("UPDATE product_creation_projects SET expected_root_count = 1 WHERE request_id = 'legacy-job'").execute(&mut *connection).await.is_err());
        assert!(sqlx::query(
            "DELETE FROM product_creation_projects WHERE request_id = 'legacy-job'"
        )
        .execute(&mut *connection)
        .await
        .is_err());
        drop(connection);
        assert!(db
            .cancel_product_creation("legacy-job", phoenix_time::utc_now())
            .await
            .unwrap());
        let mut connection = db.pool().acquire().await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_ok());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn checkout_root_upgrade_preserves_prepared_and_published_single_wrappers() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let db_path = root.join("upgrade.db");
        let db_path = db_path.to_str().unwrap();
        let parent = root.join("parent");
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let src = root.join("source");
        std::fs::create_dir(&src).unwrap();
        let git = |args: &[&str]| {
            let output = phoenix_core::git::test_command(&[
                ("user.name", "Test"),
                ("user.email", "test@example.invalid"),
            ])
            .current_dir(&src)
            .args(args)
            .output()
            .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q", "--template=/dev/null"]);
        git(&["commit", "-qm", "fixture", "--allow-empty"]);
        let pin = git(&["rev-parse", "HEAD"]);
        let identity = crate::project_root_observation::checkout_identity(&src).unwrap();
        let id = |path: &std::path::Path| {
            crate::project_root_observation::directory_identity(path).unwrap()
        };
        let prepared = parent.join("prepared-product");
        let published = parent.join("published-product-fixture");
        for wrapper in [&prepared, &published] {
            std::fs::create_dir(wrapper).unwrap();
        }
        let published_child = published.join("0-managed");
        git(&[
            "worktree",
            "add",
            "--detach",
            published_child.to_str().unwrap(),
            &pin,
        ]);
        let child = crate::project_root_observation::checkout_identity(&published_child).unwrap();
        let registration =
            phoenix_core::git::observe_linked_worktree_fingerprint(&published_child).unwrap();
        let db = Database::open_prefix_for_test(db_path, 246).await.unwrap();
        db.create_conversation(
            "legacy-member",
            "member",
            published.to_str().unwrap(),
            true,
            None,
            Some("gpt-5"),
        )
        .await
        .unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('legacy-single', 'Legacy', 0);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros) VALUES ('prepared', 'prepared-product', 'legacy-single', '', 'phoenix-native', 'claimed', 0, 0, 1, 'worker', 'token', 9999999999999999);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, published_product_id, published_conversation_id) SELECT 'published', product_conversation_id, 'legacy-single', '', 'phoenix-native', 'published', 0, 0, 1, product_conversation_id, id FROM conversations WHERE id='legacy-member';
            INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES ('prepared', 'legacy-single', 'managed', 1), ('published', 'legacy-single', 'managed', 1);")
            .execute(db.pool()).await.unwrap();
        for (request, wrapper) in [("prepared", &prepared), ("published", &published)] {
            sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity) VALUES (?1, 0, 'git_checkout', ?2, ?2, ?3, ?4, ?5)")
                .bind(request).bind(src.to_str().unwrap()).bind(&identity.checkout).bind(&identity.git_dir).bind(&identity.common_dir).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO project_parent_first_preparations (request_id, destination, parent_identity, directory_identity, generation, worker_id, claim_token) VALUES (?1, ?2, ?3, ?4, 1, 'worker', 'token')")
                .bind(request).bind(wrapper.to_str().unwrap()).bind(id(&parent)).bind(id(wrapper)).execute(db.pool()).await.unwrap();
        }
        sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES ('legacy-reservation', 'published', 1, ?1, ?2, 'present', 0, 0)")
            .bind(src.to_str().unwrap()).bind(published_child.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES ('published', 0, ?1, 'main', 'legacy-reservation')")
            .bind(&pin).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES ('legacy-reservation', ?1, ?2, ?3)")
            .bind(&child.checkout).bind(format!("{}:{registration}", child.git_dir)).bind(&child.common_dir).execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE work_scopes SET project_mapping_request_id='published' WHERE id=(SELECT work_scope_id FROM conversations WHERE id='legacy-member')")
            .execute(db.pool()).await.unwrap();
        let valid = "SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings WHERE request_id='published' AND destination=?1)";
        assert!(sqlx::query_scalar::<_, bool>(valid)
            .bind(published.to_str().unwrap())
            .fetch_one(db.pool())
            .await
            .unwrap());
        let prepared_identity = id(&prepared);
        db.pool().close().await;
        let mut db = Database::open(db_path).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        db.external_composition_parent =
            Some(workspace_preparation::ExternalCompositionParent::observe(&parent).unwrap());
        let claim = ProductCreationClaim {
            worker_id: "worker".into(),
            token: "token".into(),
            generation: 1,
            lease_until: phoenix_time::utc_now() + chrono::Duration::minutes(5),
        };
        for _ in 0..2 {
            assert_eq!(
                db.prepare_parent_first_project_directory("prepared", &claim)
                    .await
                    .unwrap(),
                prepared
            );
            assert_eq!(id(&prepared), prepared_identity);
        }
        assert_eq!(
            db.verify_published_managed_project_workspace("published")
                .await
                .unwrap(),
            published.to_str().unwrap()
        );
        for request in ["prepared", "published"] {
            assert!(!db.parent_first_checkout_is_root(request).await.unwrap());
            assert_eq!(
                db.parent_first_checkout_custody(request).await.unwrap(),
                None
            );
        }
        assert_eq!(
            crate::project_root_observation::checkout_identity(&published_child).unwrap(),
            child
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn published_parent_first_custody_survives_v233_upgrade() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("published-upgrade.db");
        let git = root.path().join("git");
        let shared = root.path().join("shared");
        let disjoint = root.path().join("disjoint");
        let destination = root.path().join("workspace");
        for dir in [&git, &shared, &disjoint, &destination] {
            std::fs::create_dir(dir).unwrap();
        }
        let db = Database::open_prefix_for_test(path.to_str().unwrap(), 233)
            .await
            .unwrap();
        db.create_conversation(
            "published-member",
            "member",
            destination.to_str().unwrap(),
            true,
            None,
            Some("gpt-5"),
        )
        .await
        .unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('published-project', 'Project', 0);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, published_product_id, published_conversation_id, accepted_at_unix_micros, updated_at_unix_micros, claim_generation) VALUES ('published-job', (SELECT product_conversation_id FROM conversations WHERE id = 'published-member'), 'published-project', '', 'phoenix-native', 'published', (SELECT product_conversation_id FROM conversations WHERE id = 'published-member'), 'published-member', 0, 0, 1);
            INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('published-job', 'published-project', 'managed');")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES ('published-job', 0, 'git_checkout', ?1, ?1, 'checkout', 'git-dir', 'common', NULL), ('published-job', 1, 'directory', ?2, ?2, NULL, NULL, NULL, 'shared')")
            .bind(git.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO project_parent_first_preparations (request_id, destination, parent_identity, directory_identity, shared_link_attempted, shared_link_identity, generation, worker_id, claim_token) VALUES ('published-job', ?1, 'parent', 'directory', 1, 'link', 1, 'worker', 'token')")
            .bind(destination.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES ('published-reservation', 'published-job', 1, ?1, ?2, 'present', 0, 0)")
            .bind(git.to_str().unwrap()).bind(destination.join("0-managed").to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::raw_sql("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES ('published-job', 0, '0123456789012345678901234567890123456789', 'main', 'published-reservation');
            INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES ('published-reservation', 'checkout', 'registration', 'common');
            UPDATE work_scopes SET project_mapping_request_id = 'published-job' WHERE id = (SELECT work_scope_id FROM conversations WHERE id = 'published-member');")
            .execute(db.pool()).await.unwrap();
        let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'published-job'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(valid, 1);
        db.pool().close().await;
        drop(db);
        let db = Database::open(path.to_str().unwrap()).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        let count: Option<i64> = sqlx::query_scalar("SELECT expected_root_count FROM product_creation_projects WHERE request_id = 'published-job'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(count, None);
        let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'published-job'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(valid, 1);
        db.create_conversation(
            "published-cleanup-conv",
            "cleanup",
            "/tmp",
            true,
            None,
            Some("gpt-5"),
        )
        .await
        .unwrap();
        let lease_until = phoenix_time::utc_now() + chrono::Duration::minutes(5);
        sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at, cleanup_worker_id, cleanup_token, cleanup_lease_until) VALUES ('published-cleanup', 'published-cleanup-conv', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't', 'worker', 'token', ?1)")
            .bind(lease_until.to_rfc3339()).execute(db.pool()).await.unwrap();
        for (id, target) in [
            ("published-git", &git),
            ("published-shared", &shared),
            ("published-disjoint", &disjoint),
        ] {
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES (?1, 'published-cleanup', 1, '/tmp', ?2, 'cleanup_required', 't', 't')")
                .bind(id).bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
        }
        let cleanup = crate::CreationCleanupJob {
            job_id: "published-cleanup".into(),
            conversation_id: "published-cleanup-conv".into(),
            intent: crate::ConversationCreationIntent {
                access_plan: None,
                cwd: "/tmp".into(),
                model: None,
                effort: None,
                text: "test".into(),
                expansion_preflighted: false,
                llm_text: None,
                skill_invocation: None,
                message_id: "message".into(),
                images: vec![],
                files: vec![],
                mode: None,
                base_branch: None,
                checkout_ref: None,
                seed_parent_id: None,
                seed_label: None,
                approved_task: None,
            },
            status: "cancelling".into(),
            generation: 1,
            worker_id: "worker".into(),
            token: "token".into(),
            lease_until,
            reservations: vec![],
        };
        for (id, target) in [("published-git", &git), ("published-shared", &shared)] {
            let error = db
                .admit_legacy_creation_cleanup(
                    &cleanup,
                    id,
                    "/tmp",
                    target.to_str().unwrap(),
                    "blocked",
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, DbError::Serialization(ref message) if message.contains("active references"))
            );
            let token: Option<String> = sqlx::query_scalar("SELECT cleanup_effect_token FROM conversation_creation_resource_reservations WHERE id = ?1")
                .bind(id).fetch_one(db.pool()).await.unwrap();
            assert!(token.is_none());
        }
        assert!(db
            .admit_legacy_creation_cleanup(
                &cleanup,
                "published-disjoint",
                "/tmp",
                disjoint.to_str().unwrap(),
                "disjoint"
            )
            .await
            .unwrap());
        let token: Option<String> = sqlx::query_scalar("SELECT cleanup_effect_token FROM conversation_creation_resource_reservations WHERE id = 'published-disjoint'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(token.as_deref(), Some("disjoint"));
    }

    async fn unbind_multiroot_for_snapshot(connection: &mut sqlx::SqliteConnection) {
        sqlx::query("UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL WHERE request_id = 'multi-job'").execute(&mut *connection).await.unwrap();
        sqlx::query("UPDATE product_creation_resource_reservations SET generation = (SELECT claim_generation FROM product_creation_jobs WHERE request_id = 'multi-job'), status = 'cleanup_required' WHERE request_id = 'multi-job'").execute(&mut *connection).await.unwrap();
        let update = "UPDATE work_scopes SET project_mapping_request_id = NULL WHERE project_mapping_request_id = 'multi-job'";
        assert!(sqlx::query(update).execute(&mut *connection).await.is_err());
        let definition: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'work_scope_project_mapping_immutable'").fetch_one(&mut *connection).await.unwrap();
        sqlx::query("DROP TRIGGER work_scope_project_mapping_immutable")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query(update).execute(&mut *connection).await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(definition.as_str()))
            .execute(&mut *connection)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn multiroot_staged_custody_retains_inputs_without_runnable_binding() {
        let root = tempfile::tempdir().unwrap();
        let git0 = root.path().join("git0");
        let git1 = root.path().join("git1");
        let shared = root.path().join("shared");
        let disjoint = root.path().join("disjoint");
        let destination = root.path().join("workspace");
        for path in [&git0, &git1, &shared, &disjoint, &destination] {
            std::fs::create_dir(path).unwrap();
        }
        let db = Database::open_in_memory().await.unwrap();
        db.create_conversation(
            "multi-member",
            "member",
            destination.to_str().unwrap(),
            true,
            None,
            Some("gpt-5"),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE conversations SET archived = 1 WHERE id = 'multi-member'")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = 'open' WHERE id = (SELECT product_conversation_id FROM conversations WHERE id = 'multi-member')").execute(db.pool()).await.unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('multi-project', 'Project', 0);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, published_product_id, published_conversation_id, accepted_at_unix_micros, updated_at_unix_micros, claim_generation) VALUES ('multi-job', (SELECT product_conversation_id FROM conversations WHERE id = 'multi-member'), 'multi-project', '', 'phoenix-native', 'delivery_pending', (SELECT product_conversation_id FROM conversations WHERE id = 'multi-member'), 'multi-member', 0, 0, 1);
            INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES ('multi-job', 'multi-project', 'managed', 3);
            UPDATE product_creation_jobs SET project_capture_required = 1 WHERE request_id = 'multi-job';")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES ('multi-job', 0, 'git_checkout', ?1, ?1, 'checkout0', 'git0', 'common0', NULL), ('multi-job', 1, 'git_checkout', ?2, ?2, 'checkout1', 'git1', 'common1', NULL), ('multi-job', 2, 'directory', ?3, ?3, NULL, NULL, NULL, 'shared')")
            .bind(git0.to_str().unwrap()).bind(git1.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO project_parent_first_preparations (request_id, destination, parent_identity, directory_identity, shared_link_attempted, shared_link_identity, generation, worker_id, claim_token) VALUES ('multi-job', ?1, 'parent', 'directory', 1, 'link', 1, 'worker', 'token')")
            .bind(destination.to_str().unwrap()).execute(db.pool()).await.unwrap();
        for (ordinal, source, common) in [(0, &git0, "common0"), (1, &git1, "common1")] {
            let reservation = format!("multi-{ordinal}");
            let target = destination.join(format!("{ordinal}-managed"));
            sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES (?1, 'multi-job', 1, ?2, ?3, 'present', 0, 0)")
                .bind(&reservation).bind(source.to_str().unwrap()).bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES ('multi-job', ?1, '0123456789012345678901234567890123456789', 'main', ?2)")
                .bind(ordinal).bind(&reservation).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES (?1, 'checkout', 'registration', ?2)")
                .bind(&reservation).bind(common).execute(db.pool()).await.unwrap();
        }
        sqlx::query("UPDATE work_scopes SET project_mapping_request_id = 'multi-job' WHERE id = (SELECT work_scope_id FROM conversations WHERE id = 'multi-member')").execute(db.pool()).await.unwrap();
        let staged_binding: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'multi-job'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(staged_binding, 1);
        let valid_custody: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM valid_project_workspace_custody WHERE request_id = 'multi-job'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(valid_custody, 1);
        {
            let mut tx = db.pool().begin().await.unwrap();
            assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .is_ok());
            tx.rollback().await.unwrap();
        }
        {
            let mut tx = db.pool().begin().await.unwrap();
            unbind_multiroot_for_snapshot(&mut tx).await;
            assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .is_ok());
            tx.rollback().await.unwrap();
        }
        {
            let mut tx = db.pool().begin().await.unwrap();
            let update = "UPDATE project_parent_first_preparations SET shared_link_identity = NULL WHERE request_id = 'multi-job'";
            assert!(sqlx::query(update).execute(&mut *tx).await.is_err());
            let trigger: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'project_parent_first_identity_immutable'").fetch_one(&mut *tx).await.unwrap();
            sqlx::query("DROP TRIGGER project_parent_first_identity_immutable")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(update).execute(&mut *tx).await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(trigger.as_str()))
                .execute(&mut *tx)
                .await
                .unwrap();
            let custody: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_custody WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
            let binding: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
            assert_eq!((custody, binding), (0, 0));
            assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .is_err());
            tx.rollback().await.unwrap();
        }
        for directory_identity in [None, Some(" ")] {
            let mut tx = db.pool().begin().await.unwrap();
            let update = "UPDATE product_creation_project_roots SET kind = 'directory', checkout_identity = NULL, git_dir_identity = NULL, common_dir_identity = NULL, directory_identity = ?1 WHERE request_id = 'multi-job' AND ordinal = 1";
            assert!(sqlx::query(update)
                .bind(directory_identity)
                .execute(&mut *tx)
                .await
                .is_err());
            let triggers = [
                "project_capture_roots_immutable_update",
                "project_capture_bound_update",
                "parent_first_bound_evidence_delete",
                "project_start_bound_delete",
                "parent_first_bound_reservation_delete",
            ];
            let mut definitions = Vec::new();
            for trigger in triggers {
                let definition: String = sqlx::query_scalar(
                    "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                )
                .bind(trigger)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                definitions.push(definition);
                sqlx::query(sqlx::AssertSqlSafe(format!("DROP TRIGGER {trigger}")))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            sqlx::query("DELETE FROM product_creation_project_physical_evidence WHERE reservation_id = 'multi-1'").execute(&mut *tx).await.unwrap();
            sqlx::query("DELETE FROM product_creation_project_root_starts WHERE request_id = 'multi-job' AND ordinal = 1").execute(&mut *tx).await.unwrap();
            sqlx::query("DELETE FROM product_creation_resource_reservations WHERE id = 'multi-1'")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(update)
                .bind(directory_identity)
                .execute(&mut *tx)
                .await
                .unwrap();
            for definition in definitions {
                sqlx::query(sqlx::AssertSqlSafe(definition.as_str()))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            let custody: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_custody WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
            let binding: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
            assert_eq!((custody, binding), (0, 0));
            assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .is_err());
            unbind_multiroot_for_snapshot(&mut tx).await;
            assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .is_err());
            tx.rollback().await.unwrap();
        }
        for column in [
            "checkout_identity",
            "git_dir_identity",
            "common_dir_identity",
        ] {
            for value in [None, Some(" ")] {
                let mut tx = db.pool().begin().await.unwrap();
                let update = format!("UPDATE product_creation_project_roots SET {column} = ?1 WHERE request_id = 'multi-job' AND ordinal = 0");
                assert!(sqlx::query(sqlx::AssertSqlSafe(update.as_str()))
                    .bind(value)
                    .execute(&mut *tx)
                    .await
                    .is_err());
                let mut definitions = Vec::new();
                for trigger in [
                    "project_capture_roots_immutable_update",
                    "project_capture_bound_update",
                ] {
                    let definition: String = sqlx::query_scalar(
                        "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                    )
                    .bind(trigger)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                    definitions.push(definition);
                    sqlx::query(sqlx::AssertSqlSafe(format!("DROP TRIGGER {trigger}")))
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                }
                sqlx::query(sqlx::AssertSqlSafe(update.as_str()))
                    .bind(value)
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                for definition in definitions {
                    sqlx::query(sqlx::AssertSqlSafe(definition.as_str()))
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                }
                let custody: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_custody WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
                let binding: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
                assert_eq!((custody, binding), (0, 0));
                assert!(input_custody::ReferenceSnapshot::read(&mut tx)
                    .await
                    .is_err());
                tx.rollback().await.unwrap();
            }
        }
        for status in ["delivery_failed", "cancelling"] {
            let mut tx = db.pool().begin().await.unwrap();
            if status == "delivery_failed" {
                sqlx::query("UPDATE product_creation_jobs SET status = 'delivery_failed' WHERE request_id = 'multi-job'").execute(&mut *tx).await.unwrap();
            } else {
                sqlx::query("UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL WHERE request_id = 'multi-job'").execute(&mut *tx).await.unwrap();
                sqlx::query("UPDATE product_creation_resource_reservations SET generation = (SELECT claim_generation FROM product_creation_jobs WHERE request_id = 'multi-job'), status = 'cleanup_required' WHERE request_id = 'multi-job'").execute(&mut *tx).await.unwrap();
            }
            let runnable: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = 'multi-job'").fetch_one(&mut *tx).await.unwrap();
            assert_eq!(runnable, 0);
            let snapshot = input_custody::ReferenceSnapshot::read(&mut tx)
                .await
                .unwrap();
            for path in [&git0, &git1, &shared] {
                assert!(snapshot.conflicts("other", path).unwrap());
            }
            assert!(!snapshot.conflicts("other", &disjoint).unwrap());
            assert_eq!(
                snapshot
                    .rows()
                    .iter()
                    .filter(|(kind, _, _, owner, _)| kind == "scope-project-root"
                        && owner.as_deref() == Some("multi-job"))
                    .count(),
                3
            );
            tx.rollback().await.unwrap();
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn cancelling_after_first_settlement_and_second_admission_retains_evidence() {
        let root = tempfile::tempdir().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("partial-job", &intent(root.path().to_str().unwrap(), ""))
            .await
            .unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('partial-project', 'Project', 0);
            INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES ('partial-job', 'partial-project', 'managed', 3);
            UPDATE product_creation_jobs SET project_capture_required = 1 WHERE request_id = 'partial-job';
            INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES ('partial-job', 0, 'git_checkout', '/partial/source0', '/partial/source0', 'checkout0', 'git0', 'common0', NULL), ('partial-job', 1, 'git_checkout', '/partial/source1', '/partial/source1', 'checkout1', 'git1', 'common1', NULL), ('partial-job', 2, 'directory', '/partial/shared', '/partial/shared', NULL, NULL, NULL, 'shared');")
            .execute(db.pool()).await.unwrap();
        let claimed = db
            .claim_project_product_creation(
                "partial-job",
                "worker",
                "claim",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let claim = claimed.claim;
        sqlx::query("INSERT INTO project_parent_first_preparations (request_id, destination, parent_identity, directory_identity, shared_link_attempted, shared_link_identity, generation, worker_id, claim_token) VALUES ('partial-job', '/partial/workspace', 'parent', 'directory', 1, 'link', ?1, 'worker', 'claim')")
            .bind(claim.generation).execute(db.pool()).await.unwrap();
        for (ordinal, status) in [(0, "present"), (1, "reserved")] {
            let reservation = format!("partial-{ordinal}");
            sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES (?1, 'partial-job', ?2, ?3, ?4, ?5, 0, 0)")
                .bind(&reservation).bind(claim.generation).bind(format!("/partial/source{ordinal}")).bind(format!("/partial/workspace/{ordinal}-managed")).bind(status).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES ('partial-job', ?1, '0123456789012345678901234567890123456789', 'main', ?2)")
                .bind(ordinal).bind(&reservation).execute(db.pool()).await.unwrap();
        }
        sqlx::query("INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES ('partial-0', 'checkout', 'registration', 'common0')").execute(db.pool()).await.unwrap();
        assert!(db
            .admit_project_creation_effect("partial-job", 1, &claim, "effect")
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("partial-job", now)
            .await
            .unwrap());
        let status: String = sqlx::query_scalar(
            "SELECT status FROM product_creation_jobs WHERE request_id='partial-job'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(status, "cleanup_ambiguous");
        let retained: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM product_creation_project_roots WHERE request_id='partial-job'), (SELECT count(*) FROM product_creation_project_root_starts WHERE request_id='partial-job'), (SELECT count(*) FROM product_creation_project_physical_evidence WHERE reservation_id='partial-0'), (SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id='partial-job')")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(retained, (3, 2, 1, 1));
        let statuses: Vec<String> = sqlx::query_scalar("SELECT status FROM product_creation_resource_reservations WHERE request_id='partial-job' ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert_eq!(statuses, ["cleanup_required", "cleanup_required"]);
        assert!(!db
            .project_creation_effect_is_live("partial-job", 1, &claim, "effect")
            .await
            .unwrap());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn legacy_parent_first_intent_retains_both_inputs_after_upgrade() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("parent-first-upgrade.db");
        let git = directory.path().join("git");
        let shared = directory.path().join("shared");
        let disjoint = directory.path().join("disjoint");
        for path in [&git, &shared, &disjoint] {
            std::fs::create_dir(path).unwrap();
        }
        let destination = directory.path().join("workspace");
        let db = Database::open_prefix_for_test(path.to_str().unwrap(), 233)
            .await
            .unwrap();
        sqlx::raw_sql("INSERT INTO named_projects (id, name, created_at_us) VALUES ('legacy-parent', 'Legacy', 0);
            INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros) VALUES ('legacy-parent-job', 'legacy-parent-product', 'legacy-parent', '', 'phoenix-native', 'claimed', 0, 0, 1, 'worker', 'token', 100);
            INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('legacy-parent-job', 'legacy-parent', 'managed');")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES ('legacy-parent-job', 0, 'git_checkout', ?1, ?1, 'checkout', 'git-dir', 'common', NULL), ('legacy-parent-job', 1, 'directory', ?2, ?2, NULL, NULL, NULL, 'shared')")
            .bind(git.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO project_parent_first_preparations (request_id, destination, parent_identity, generation, worker_id, claim_token) VALUES ('legacy-parent-job', ?1, 'parent', 1, 'worker', 'token')")
            .bind(destination.to_str().unwrap()).execute(db.pool()).await.unwrap();
        db.pool().close().await;
        drop(db);
        let db = Database::open(path.to_str().unwrap()).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        let mut connection = db.pool().acquire().await.unwrap();
        let snapshot = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert_eq!(
            snapshot
                .rows()
                .iter()
                .filter(|(kind, _, _, owner, _)| kind == "job-project-root"
                    && owner.as_deref() == Some("legacy-parent-job"))
                .count(),
            2
        );
        assert!(snapshot.conflicts("other", &git).unwrap());
        assert!(snapshot.conflicts("other", &shared).unwrap());
        assert!(!snapshot.conflicts("other", &disjoint).unwrap());
        assert!(sqlx::query("UPDATE product_creation_project_roots SET resolved_path = '/replacement' WHERE request_id = 'legacy-parent-job' AND ordinal = 1").execute(&mut *connection).await.is_err());
        assert!(sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id = 'legacy-parent-job' AND ordinal = 1").execute(&mut *connection).await.is_err());
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_roots_immutable_delete")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id = 'legacy-parent-job' AND ordinal = 1").execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_err());
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("UPDATE project_parent_first_preparations SET directory_identity = 'directory' WHERE request_id = 'legacy-parent-job'")
            .execute(&mut *connection).await.unwrap();
        sqlx::query("INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES ('legacy-reservation', 'legacy-parent-job', 1, ?1, ?2, 'reserved', 0, 0)")
            .bind(git.to_str().unwrap()).bind(destination.join("0-managed").to_str().unwrap()).execute(&mut *connection).await.unwrap();
        sqlx::query("INSERT INTO product_creation_project_root_starts (request_id, ordinal, exact_checkout_oid, logical_base, reservation_id) VALUES ('legacy-parent-job', 0, '0123456789012345678901234567890123456789', 'main', 'legacy-reservation')")
            .execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_ok());
        sqlx::query("INSERT INTO product_creation_project_physical_evidence (reservation_id, checkout_identity, registration_identity, common_identity) VALUES ('legacy-reservation', 'checkout', 'registration', 'common')")

            .execute(&mut *connection).await.unwrap();
        sqlx::query("UPDATE product_creation_resource_reservations SET status = 'present' WHERE id = 'legacy-reservation'")
            .execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_ok());
        sqlx::query("UPDATE product_creation_project_physical_evidence SET common_identity = 'wrong' WHERE reservation_id = 'legacy-reservation'")
            .execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_err());
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        let (tx, result) = input_custody::custody_preflight(db.pool(), |references, _| {
            references.conflicts("other", &disjoint)
        })
        .await
        .unwrap();
        assert!(!result.unwrap());
        tx.rollback().await.unwrap();
        let (tx, result) = input_custody::custody_preflight(db.pool(), |references, _| {
            references.conflicts("other", &shared)
        })
        .await
        .unwrap();
        assert!(result.unwrap());
        tx.rollback().await.unwrap();

        let now = phoenix_time::utc_now();
        let lease_until = now + chrono::Duration::minutes(5);
        sqlx::query("UPDATE product_creation_jobs SET attempt_count = 4, claim_lease_until_unix_micros = ?1 WHERE request_id = 'legacy-parent-job'")
            .bind(datetime_to_unix_micros(lease_until))
            .execute(db.pool()).await.unwrap();
        let claim = ProductCreationClaim {
            worker_id: "worker".into(),
            token: "token".into(),
            generation: 1,
            lease_until,
        };
        assert!(db
            .schedule_product_creation_retry("legacy-parent-job", &claim, "exhausted", now)
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("legacy-parent-job")
                .await
                .unwrap()
                .unwrap()
                .status,
            "failed"
        );
        let mut connection = db.pool().acquire().await.unwrap();
        let failed = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert!(failed.conflicts("other", &git).unwrap());
        assert!(failed.conflicts("other", &shared).unwrap());
        assert!(!failed.conflicts("other", &disjoint).unwrap());
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_roots_immutable_delete")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id = 'legacy-parent-job' AND ordinal = 1").execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_err());
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        db.create_conversation(
            "failed-cleanup-conv",
            "cleanup",
            "/tmp",
            true,
            None,
            Some("gpt-5"),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, generation, intent_json, accepted_at, created_at, updated_at, cleanup_worker_id, cleanup_token, cleanup_lease_until) VALUES ('failed-cleanup', 'failed-cleanup-conv', 'cancelling', 'validate_intent', 1, '{}', 't', 't', 't', 'worker', 'token', ?1)")
            .bind(lease_until.to_rfc3339()).execute(db.pool()).await.unwrap();
        for (id, target) in [
            ("failed-git", &git),
            ("failed-shared", &shared),
            ("failed-workspace", &destination),
            ("failed-workspace-child", &destination.join("nested")),
            ("failed-disjoint", &disjoint),
        ] {
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES (?1, 'failed-cleanup', 1, '/tmp', ?2, 'cleanup_required', 't', 't')")
                .bind(id).bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
        }
        let cleanup = crate::CreationCleanupJob {
            job_id: "failed-cleanup".into(),
            conversation_id: "failed-cleanup-conv".into(),
            intent: crate::ConversationCreationIntent {
                access_plan: None,
                cwd: "/tmp".into(),
                model: None,
                effort: None,
                text: "test".into(),
                expansion_preflighted: false,
                llm_text: None,
                skill_invocation: None,
                message_id: "message".into(),
                images: vec![],
                files: vec![],
                mode: None,
                base_branch: None,
                checkout_ref: None,
                seed_parent_id: None,
                seed_label: None,
                approved_task: None,
            },
            status: "cancelling".into(),
            generation: 1,
            worker_id: "worker".into(),
            token: "token".into(),
            lease_until,
            reservations: vec![],
        };
        for (id, target) in [("failed-git", &git), ("failed-shared", &shared)] {
            let error = db
                .admit_legacy_creation_cleanup(
                    &cleanup,
                    id,
                    "/tmp",
                    target.to_str().unwrap(),
                    "blocked-effect",
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, DbError::Serialization(ref message) if message.contains("active references"))
            );
            let token: Option<String> = sqlx::query_scalar("SELECT cleanup_effect_token FROM conversation_creation_resource_reservations WHERE id = ?1").bind(id).fetch_one(db.pool()).await.unwrap();
            assert!(token.is_none());
        }
        for (id, target) in [
            ("failed-workspace", destination.clone()),
            ("failed-workspace-child", destination.join("nested")),
        ] {
            let error = db
                .admit_legacy_creation_cleanup(
                    &cleanup,
                    id,
                    "/tmp",
                    target.to_str().unwrap(),
                    "blocked-effect",
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error, DbError::Serialization(ref message) if message.contains("parent-first custody"))
            );
            let token: Option<String> = sqlx::query_scalar("SELECT cleanup_effect_token FROM conversation_creation_resource_reservations WHERE id = ?1").bind(id).fetch_one(db.pool()).await.unwrap();
            assert!(token.is_none());
        }
        assert!(db
            .admit_legacy_creation_cleanup(
                &cleanup,
                "failed-disjoint",
                "/tmp",
                disjoint.to_str().unwrap(),
                "disjoint-effect"
            )
            .await
            .unwrap());
        let token: Option<String> = sqlx::query_scalar("SELECT cleanup_effect_token FROM conversation_creation_resource_reservations WHERE id = 'failed-disjoint'").fetch_one(db.pool()).await.unwrap();
        assert_eq!(token.as_deref(), Some("disjoint-effect"));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn private_project_capture_rejects_reserved_and_replaced_roots_but_replays() {
        let db = Database::open_in_memory().await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let git = temp.path().join("git");
        let shared = temp.path().join("shared");
        std::fs::create_dir(&git).unwrap();
        std::fs::create_dir(&shared).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&git)
            .status()
            .unwrap()
            .success());
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('custody-project', 'Project', 0)").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('custody-project', 0, 'git_checkout', ?1), ('custody-project', 1, 'directory', ?2)")
            .bind(git.to_str().unwrap()).bind(shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        let project = db
            .get_project_blueprint("custody-project")
            .await
            .unwrap()
            .unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let mut direct = intent(git.to_str().unwrap(), "private project");
        direct.workspace = ProductCreationWorkspace::UseThisCheckout;
        let accepted = db
            .accept_private_direct_project_classified(
                "project-before",
                "custody-project",
                Some(&capture),
                |_| Ok(direct.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(
            accepted,
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        let mut connection = db.pool().acquire().await.unwrap();
        let references = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert!(references
            .rows()
            .iter()
            .all(|(kind, _, _, owner, _)| !(kind == "job-cwd"
                && owner.as_deref() == Some("project-before"))));
        assert_eq!(
            references
                .rows()
                .iter()
                .filter(|(kind, _, _, owner, _)| {
                    kind == "job-project-root" && owner.as_deref() == Some("project-before")
                })
                .count(),
            2,
            "snapshot must retain every captured Project root"
        );
        assert!(references.conflicts("other", &git).unwrap());
        assert!(references.conflicts("other", &shared).unwrap());
        let disjoint = temp.path().join("disjoint");
        std::fs::create_dir(&disjoint).unwrap();
        assert!(!references.conflicts("other", &disjoint).unwrap());
        let replaced = sqlx::query("INSERT OR REPLACE INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros) SELECT request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros FROM product_creation_jobs WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.unwrap();
        assert_eq!(replaced.rows_affected(), 0);
        assert!(sqlx::query("INSERT OR REPLACE INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) SELECT request_id, project_id, git_policy, expected_root_count FROM product_creation_projects WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.is_err());
        assert!(sqlx::query("INSERT OR REPLACE INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path) SELECT request_id, ordinal, kind, location, resolved_path FROM product_creation_project_roots WHERE request_id = 'project-before' AND ordinal = 1")
            .execute(&mut *connection).await.is_err());
        assert!(sqlx::query("UPDATE product_creation_project_roots SET resolved_path = '/replacement' WHERE request_id = 'project-before' AND ordinal = 1")
            .execute(&mut *connection).await.is_err());
        assert!(sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id = 'project-before' AND ordinal = 1")
            .execute(&mut *connection).await.is_err());
        assert!(sqlx::query("UPDATE product_creation_projects SET git_policy = 'managed' WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.is_err());
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_roots_immutable_delete")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id = 'project-before' AND ordinal = 1")
            .execute(&mut *connection).await.unwrap();
        assert!(sqlx::query("INSERT OR REPLACE INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path) SELECT request_id, ordinal, kind, location, resolved_path FROM product_creation_project_roots WHERE request_id = 'project-before' AND ordinal = 0")
            .execute(&mut *connection).await.is_err());
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_err());
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_parent_retained")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DELETE FROM product_creation_projects WHERE request_id = 'project-before'")
            .execute(&mut *connection)
            .await
            .unwrap();
        assert!(matches!(
            input_custody::ReferenceSnapshot::read(&mut connection).await,
            Err(DbError::Serialization(_))
        ));
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        assert!(sqlx::query("UPDATE product_creation_projects SET expected_root_count = 1 WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.is_err());
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_expected_root_count_immutable")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("UPDATE product_creation_projects SET expected_root_count = NULL WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.unwrap();
        assert!(input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .is_err());
        sqlx::query("UPDATE product_creation_jobs SET status = 'claimed', claim_worker_id = 'worker', claim_token = 'token', claim_lease_until_unix_micros = 9999999999999999 WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.unwrap();
        sqlx::query("INSERT INTO project_unowned_preparations (request_id, destination, parent_identity, generation, worker_id, claim_token) SELECT request_id, '/legacy-preparation', 'parent', claim_generation, claim_worker_id, claim_token FROM product_creation_jobs WHERE request_id = 'project-before'")
            .execute(&mut *connection).await.unwrap();
        let legacy = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert!(legacy.conflicts("other", &git).unwrap());
        assert!(legacy.conflicts("other", &shared).unwrap());
        assert!(!legacy.conflicts("other", &disjoint).unwrap());
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        let other_git = temp.path().join("other-git");
        let other_shared = temp.path().join("other-shared");
        std::fs::create_dir(&other_git).unwrap();
        std::fs::create_dir(&other_shared).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&other_git)
            .status()
            .unwrap()
            .success());
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('other-project', 'Other', 0)").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('other-project', 0, 'git_checkout', ?1), ('other-project', 1, 'directory', ?2)")
            .bind(other_git.to_str().unwrap()).bind(other_shared.to_str().unwrap()).execute(db.pool()).await.unwrap();
        let other_project = db
            .get_project_blueprint("other-project")
            .await
            .unwrap()
            .unwrap();
        let other_capture =
            crate::project_root_observation::validate_project_capture(&other_project).unwrap();
        let mut identifier_intent = direct.clone();
        identifier_intent.cwd = "project-identifier".into();
        assert!(matches!(
            db.accept_private_direct_project_classified(
                "project-concurrent",
                "other-project",
                Some(&other_capture),
                |_| Ok(identifier_intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        let mut connection = db.pool().acquire().await.unwrap();
        let references = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert!(!references.conflicts("other", &disjoint).unwrap());
        assert!(references.conflicts("other", &shared).unwrap());
        assert!(references.conflicts("other", &other_git).unwrap());
        assert!(references.conflicts("other", &other_shared).unwrap());
        drop(connection);
        sqlx::query("DELETE FROM product_creation_jobs WHERE request_id = 'project-concurrent'")
            .execute(db.pool())
            .await
            .unwrap();
        let owner = intent(git.to_str().unwrap(), "owner");
        db.accept_product_creation("project-owner", &owner)
            .await
            .unwrap();
        let mut connection = db.pool().acquire().await.unwrap();
        let references = input_custody::ReferenceSnapshot::read(&mut connection)
            .await
            .unwrap();
        assert!(references
            .rows()
            .iter()
            .any(|(kind, _, _, owner, _)| kind == "job-cwd"
                && owner.as_deref() == Some("project-owner")));
        assert!(references.conflicts("project-before", &git).unwrap());
        drop(connection);
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_product_creation(
                "project-owner",
                "worker",
                "token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "project-reservation",
                "project-owner",
                &claim.claim,
                git.to_str().unwrap(),
                shared.to_str().unwrap(),
                now
            )
            .await
            .unwrap());
        let replay = db
            .accept_private_direct_project_classified(
                "project-before",
                "custody-project",
                Some(&capture),
                |_| Ok(direct.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(replay, ProductCreationAcceptOutcome::Replayed(_)));
        assert!(db
            .accept_private_direct_project_classified(
                "project-blocked",
                "custody-project",
                Some(&capture),
                |_| Ok(direct.clone())
            )
            .await
            .established()
            .unwrap()
            .is_err());
        sqlx::query("UPDATE product_creation_resource_reservations SET status = 'released' WHERE id = 'project-reservation'").execute(db.pool()).await.unwrap();
        std::fs::rename(&shared, temp.path().join("old-shared")).unwrap();
        std::fs::create_dir(&shared).unwrap();
        assert!(db
            .accept_private_direct_project_classified(
                "project-stale",
                "custody-project",
                Some(&capture),
                |_| Ok(direct.clone())
            )
            .await
            .established()
            .unwrap()
            .is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn single_checkout_upgrade_preserves_existing_multiroot_capture_on_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("upgrade.db");
        let checkout_one = temp.path().join("first");
        let checkout_two = temp.path().join("second");
        let shared = temp.path().join("shared");
        for checkout in [&checkout_one, &checkout_two] {
            std::fs::create_dir(checkout).unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q"])
                .arg(checkout)
                .status()
                .unwrap()
                .success());
        }
        std::fs::create_dir(&shared).unwrap();
        let db = Database::open_prefix_for_test(path.to_str().unwrap(), 243)
            .await
            .unwrap();
        #[cfg(target_os = "macos")]
        let db = {
            use std::os::unix::fs::PermissionsExt;
            let parent = temp.path().canonicalize().unwrap().join("parent");
            std::fs::create_dir(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut db = db;
            db.external_composition_parent =
                Some(workspace_preparation::ExternalCompositionParent::observe(&parent).unwrap());
            db
        };
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('old', 'Old', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for (ordinal, kind, root) in [
            (0, "git_checkout", &checkout_one),
            (1, "git_checkout", &checkout_two),
            (2, "directory", &shared),
        ] {
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('old', ?1, ?2, ?3)").bind(ordinal).bind(kind).bind(root.to_str().unwrap()).execute(db.pool()).await.unwrap();
        }
        let project = db.get_project_blueprint("old").await.unwrap().unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        sqlx::query("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros) VALUES ('old-request', 'old-product', 'old', 'inspect', 'phoenix-native', 'accepted', 0, 0)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy, expected_root_count) VALUES ('old-request', 'old', 'managed', 3)")
            .execute(db.pool()).await.unwrap();
        for (ordinal, (kind, location, resolved, identity, directory_identity)) in
            capture.roots().iter().enumerate()
        {
            sqlx::query("INSERT INTO product_creation_project_roots (request_id, ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity) VALUES ('old-request', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")
                .bind(i64::try_from(ordinal).unwrap()).bind(kind).bind(location).bind(resolved)
                .bind(identity.as_ref().map(|value| &value.checkout))
                .bind(identity.as_ref().map(|value| &value.git_dir))
                .bind(identity.as_ref().map(|value| &value.common_dir))
                .bind(directory_identity).execute(db.pool()).await.unwrap();
        }
        sqlx::query("INSERT INTO managed_project_members (request_id) VALUES ('old-request')")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .managed_project_plan("old-request")
            .await
            .unwrap()
            .shared()
            .is_some());
        db.pool().close().await;
        drop(db);
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(
            db.managed_project_plan("old-request")
                .await
                .unwrap()
                .roots()
                .len(),
            3
        );
        assert!(db
            .managed_project_plan("old-request")
            .await
            .unwrap()
            .shared()
            .is_some());
        assert!(sqlx::query("UPDATE product_creation_projects SET expected_root_count=1 WHERE request_id='old-request'").execute(db.pool()).await.is_err());
        assert!(sqlx::query("DELETE FROM product_creation_project_roots WHERE request_id='old-request' AND kind='directory'").execute(db.pool()).await.is_err());
        db.pool().close().await;
        drop(db);
        let reopened = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(
            reopened
                .managed_project_plan("old-request")
                .await
                .unwrap()
                .roots()
                .len(),
            3
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn single_checkout_capture_rejects_missing_and_tampered_roots() {
        let db = Database::open_in_memory().await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&checkout)
            .status()
            .unwrap()
            .success());
        #[cfg(target_os = "macos")]
        let db = {
            use std::os::unix::fs::PermissionsExt;
            let parent = temp.path().canonicalize().unwrap().join("parent");
            std::fs::create_dir(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut db = db;
            db.external_composition_parent =
                Some(workspace_preparation::ExternalCompositionParent::observe(&parent).unwrap());
            db
        };
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('single', 'Single', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('single', 0, 'git_checkout', ?1)").bind(checkout.to_str().unwrap()).execute(db.pool()).await.unwrap();
        let project = db.get_project_blueprint("single").await.unwrap().unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let expected = vec![(
            "git_checkout".to_string(),
            checkout.to_str().unwrap().to_string(),
        )];
        let request = intent("single", "inspect");
        db.accept_managed_project_member_classified(
            "single-request",
            "single",
            &expected,
            Some(&capture),
            |_| Ok(request.clone()),
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        let plan = db.managed_project_plan("single-request").await.unwrap();
        assert_eq!(plan.roots().len(), 1);
        assert!(plan.shared().is_none());
        assert!(sqlx::query("UPDATE product_creation_projects SET expected_root_count=3 WHERE request_id='single-request'").execute(db.pool()).await.is_err());
        assert!(sqlx::query("UPDATE product_creation_project_roots SET checkout_identity='' WHERE request_id='single-request'").execute(db.pool()).await.is_err());
        assert!(sqlx::query(
            "DELETE FROM product_creation_project_roots WHERE request_id='single-request'"
        )
        .execute(db.pool())
        .await
        .is_err());
        assert_eq!(
            db.managed_project_plan("single-request")
                .await
                .unwrap()
                .roots()
                .len(),
            1
        );
    }

    #[cfg(unix)]
    fn paused_intent(intent: &ProductCreationIntent) -> PausedProjectIntent<'_> {
        PausedProjectIntent {
            cwd: &intent.cwd,
            objective: &intent.objective,
            model: intent.model.as_deref(),
            effort: intent.effort.map(ModelEffort::as_wire_name),
            llm_language: Some(intent.llm_language.as_str()),
            access_plan: intent.access_plan.as_deref(),
            workspace: intent.workspace.as_str(),
            images: &intent.images,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn paused_settlement_reserves_successor_and_fences_late_admission() {
        let db = Database::open_in_memory().await.unwrap();
        let roots = vec![
            ("git_checkout".to_string(), "/tmp/a".to_string()),
            ("git_checkout".to_string(), "/tmp/b".to_string()),
        ];
        let mut requested = intent("/tmp/a", "objective");
        requested.images = vec![
            ProductCreationImage {
                media_type: "image/png".into(),
                data: "Zmlyc3Q=".into(),
            },
            ProductCreationImage {
                media_type: "image/png".into(),
                data: "c2Vjb25k".into(),
            },
        ];
        let snapshot = paused_intent(&requested);
        let settle = || {
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &roots,
                &snapshot,
                |_| Ok(requested.clone()),
            )
        };
        let (first, second) = tokio::join!(settle(), settle());
        let first = first.established().unwrap().unwrap();
        let second = second.established().unwrap().unwrap();
        let (PausedProjectSettlement::Successor(first), PausedProjectSettlement::Successor(second)) =
            (first, second)
        else {
            panic!("expected successor");
        };
        assert_eq!(first, second);
        let (stored_fingerprint,): (String,) = sqlx::query_as(
            "SELECT intent_fingerprint FROM project_paused_settlements WHERE request_id='old'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(!stored_fingerprint.contains("objective"));
        assert!(!stored_fingerprint.contains("Zmlyc3Q="));
        let retained_payload_tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN (
                'project_paused_settlement_intents',
                'project_paused_settlement_roots',
                'project_paused_settlement_images'
            )",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(retained_payload_tables, 0);
        let replay = db
            .settle_managed_project_request_classified("old", "project", &roots, &snapshot, |_| {
                Ok(requested.clone())
            })
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(replay, PausedProjectSettlement::Successor(id) if id == first));
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        let mut different = requested.clone();
        different.objective.push_str(" modified");
        let different_snapshot = paused_intent(&different);
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &roots,
                &different_snapshot,
                |_| Ok(different.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let mut reordered_roots = roots.clone();
        reordered_roots.reverse();
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &reordered_roots,
                &snapshot,
                |_| Ok(requested.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let mut reordered_images = requested.clone();
        reordered_images.images.reverse();
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &roots,
                &paused_intent(&reordered_images),
                |_| Ok(reordered_images.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let mut different_roots = roots.clone();
        different_roots[0].1.push_str("-changed");
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &different_roots,
                &snapshot,
                |_| Ok(requested.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "another-project",
                &roots,
                &snapshot,
                |_| Ok(requested.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let mut with_image = requested.clone();
        with_image.images.push(ProductCreationImage {
            media_type: "image/png".into(),
            data: "dGVzdA==".into(),
        });
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "old",
                "project",
                &roots,
                &paused_intent(&with_image),
                |_| Ok(with_image.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.accept_managed_project_member_classified("old", "project", &roots, None, |_| Ok(
                requested.clone()
            ),)
                .await
                .established()
                .unwrap()
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        assert!(matches!(
            db.accept_product_creation("old", &requested).await.unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn managed_member_admission_is_atomic_and_distinct_from_unbound_jobs() {
        let db = Database::open_in_memory().await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        #[cfg(target_os = "macos")]
        let db = {
            use std::os::unix::fs::PermissionsExt;
            let parent = temp.path().canonicalize().unwrap().join("parent");
            std::fs::create_dir(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut db = db;
            db.external_composition_parent =
                Some(workspace_preparation::ExternalCompositionParent::observe(&parent).unwrap());
            db
        };
        let paths: Vec<_> = ["one", "two", "shared"]
            .iter()
            .map(|name| temp.path().join(name))
            .collect();
        for path in &paths {
            std::fs::create_dir(path).unwrap();
        }
        for path in &paths[..2] {
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q"])
                .arg(path)
                .status()
                .unwrap()
                .success());
        }
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('p', 'Project', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for (ordinal, path) in paths.iter().enumerate() {
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('p', ?1, ?2, ?3)")
                .bind(i64::try_from(ordinal).unwrap()).bind(if ordinal < 2 { "git_checkout" } else { "directory" }).bind(path.to_str().unwrap()).execute(db.pool()).await.unwrap();
        }
        let project = db.get_project_blueprint("p").await.unwrap().unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let expected: Vec<(String, String)> = paths
            .iter()
            .enumerate()
            .map(|(i, path)| {
                (
                    if i < 2 { "git_checkout" } else { "directory" }.into(),
                    path.to_str().unwrap().into(),
                )
            })
            .collect();
        let mut intent = intent("p", "inspect");
        intent.images = vec![
            ProductCreationImage {
                media_type: "image/png".into(),
                data: "YWJj".into(),
            },
            ProductCreationImage {
                media_type: "image/jpeg".into(),
                data: "ZGVm".into(),
            },
        ];
        for (mode, suffix) in [
            (ProductCreationWorkspace::ManagedWorktree, "managed-mode"),
            (ProductCreationWorkspace::UseThisCheckout, "direct-mode"),
        ] {
            let mut submitted = intent.clone();
            submitted.workspace = mode;
            let lost_original = format!("{suffix}-lost-original");
            let lost_snapshot = paused_intent(&submitted);
            let PausedProjectSettlement::Successor(unbound) = db
                .settle_managed_project_request_classified(
                    &lost_original,
                    "p",
                    &expected,
                    &lost_snapshot,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap()
            else {
                panic!("expected reserved request")
            };
            let PausedProjectSettlement::Successor(replacement) = db
                .settle_managed_project_request_classified(
                    &unbound,
                    "p",
                    &expected,
                    &lost_snapshot,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap()
            else {
                panic!("unbound settlement must reserve a replacement")
            };
            assert!(matches!(db.settle_managed_project_request_classified(
                &unbound, "p", &expected, &lost_snapshot, |_| Ok(submitted.clone()),
            ).await.established().unwrap().unwrap(), PausedProjectSettlement::Successor(id) if id == replacement));
            assert!(matches!(
                db.accept_managed_project_member_classified(
                    &unbound,
                    "p",
                    &expected,
                    None,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            let competing_old = format!("{suffix}-competing-old");
            let PausedProjectSettlement::Successor(competing_id) = db
                .settle_managed_project_request_classified(
                    &competing_old,
                    "p",
                    &expected,
                    &lost_snapshot,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap()
            else {
                panic!("expected reserved request")
            };
            let mut competing_request = submitted.clone();
            competing_request.objective.push_str(" changed");
            let competing_snapshot = paused_intent(&competing_request);
            let (one, two) = tokio::join!(
                db.bind_project_successor_submission_classified(
                    &competing_id,
                    "p",
                    &expected,
                    &lost_snapshot
                ),
                db.bind_project_successor_submission_classified(
                    &competing_id,
                    "p",
                    &expected,
                    &competing_snapshot
                ),
            );
            let one = one.established().unwrap().unwrap();
            let two = two.established().unwrap().unwrap();
            assert!(matches!(
                (one, two),
                (
                    ProjectSubmissionBinding::Proceed,
                    ProjectSubmissionBinding::Conflict
                ) | (
                    ProjectSubmissionBinding::Conflict,
                    ProjectSubmissionBinding::Proceed
                )
            ));
            let race_id = format!("{suffix}-concurrent");
            let snapshot = paused_intent(&submitted);
            let (admission, settlement) = tokio::join!(
                db.accept_managed_project_member_classified(
                    &race_id,
                    "p",
                    &expected,
                    Some(&capture),
                    |_| Ok(submitted.clone()),
                ),
                db.settle_managed_project_request_classified(
                    &race_id,
                    "p",
                    &expected,
                    &snapshot,
                    |_| Ok(submitted.clone()),
                ),
            );
            match (
                admission.established().unwrap().unwrap(),
                settlement.established().unwrap().unwrap(),
            ) {
                (
                    ProductCreationAcceptOutcome::Accepted(job),
                    PausedProjectSettlement::Accepted(id),
                ) => {
                    assert_eq!(job.product_conversation_id.as_str(), id);
                }
                (ProductCreationAcceptOutcome::Conflict, PausedProjectSettlement::Successor(_)) => {
                    assert!(db
                        .load_product_creation_job(&race_id)
                        .await
                        .unwrap()
                        .is_none());
                }
                outcome => panic!("inconsistent admission and settlement: {outcome:?}"),
            }
            let race_original = format!("{suffix}-bound-race-original");
            let PausedProjectSettlement::Successor(race_successor) = db
                .settle_managed_project_request_classified(
                    &race_original,
                    "p",
                    &expected,
                    &snapshot,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap()
            else {
                panic!("expected reserved successor")
            };
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &race_successor,
                    "p",
                    &expected,
                    &snapshot
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Proceed
            );
            let (admitted, settled) = tokio::join!(
                db.accept_managed_project_member_with_submission_classified(
                    &race_successor,
                    "p",
                    &expected,
                    Some(&capture),
                    Some(&snapshot),
                    |_| Ok(submitted.clone())
                ),
                db.settle_managed_project_request_classified(
                    &race_successor,
                    "p",
                    &expected,
                    &snapshot,
                    |_| Ok(submitted.clone())
                ),
            );
            match (
                admitted.established().unwrap().unwrap(),
                settled.established().unwrap().unwrap(),
            ) {
                (
                    ProductCreationAcceptOutcome::Accepted(job),
                    PausedProjectSettlement::Accepted(id),
                ) => assert_eq!(job.product_conversation_id.as_str(), id),
                (ProductCreationAcceptOutcome::Conflict, PausedProjectSettlement::Successor(_)) => {
                    assert!(db
                        .load_product_creation_job(&race_successor)
                        .await
                        .unwrap()
                        .is_none());
                }
                outcome => panic!("inconsistent reserved admission and settlement: {outcome:?}"),
            }
            let original = format!("{suffix}-accepted-first");
            assert!(matches!(
                db.accept_managed_project_member_classified(
                    &original,
                    "p",
                    &expected,
                    Some(&capture),
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Accepted(_)
            ));
            assert!(matches!(
                db.settle_managed_project_request_classified(
                    &original,
                    "p",
                    &expected,
                    &paused_intent(&submitted),
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                PausedProjectSettlement::Accepted(_)
            ));
            let old = format!("{suffix}-settled-first");
            let PausedProjectSettlement::Successor(successor) = db
                .settle_managed_project_request_classified(
                    &old,
                    "p",
                    &expected,
                    &paused_intent(&submitted),
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap()
            else {
                panic!("expected successor")
            };
            assert!(matches!(
                db.accept_managed_project_member_classified(&old, "p", &expected, None, |_| Ok(
                    submitted.clone()
                ),)
                    .await
                    .established()
                    .unwrap()
                    .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            // The explicit settlement of a lost, unbound POST binds the same raw fields.
            let mut first_binding = paused_intent(&submitted);
            first_binding.model = None;
            first_binding.llm_language = None;
            first_binding.access_plan = None;
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    &first_binding,
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Proceed
            );
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    &first_binding,
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Proceed
            );
            let expected_binding =
                paused_project_intent_fingerprint("p", &expected, &first_binding);
            let saved_binding: Option<String> = sqlx::query_scalar(
                "SELECT successor_submission_fingerprint FROM project_paused_settlements WHERE successor_request_id=?1",
            )
            .bind(&successor)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(saved_binding.as_deref(), Some(expected_binding.as_str()));
            let mut explicit = paused_intent(&submitted);
            explicit.model = Some("an-explicit-default");
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &successor, "p", &expected, &explicit,
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Conflict
            );
            let successor_fields = first_binding;
            let further = db
                .settle_managed_project_request_classified(
                    &successor,
                    "p",
                    &expected,
                    &successor_fields,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap();
            let PausedProjectSettlement::Successor(further_id) = further else {
                panic!("expected further successor")
            };
            assert!(matches!(db.settle_managed_project_request_classified(
                &successor, "p", &expected, &successor_fields, |_| Ok(submitted.clone()),
            ).await.established().unwrap().unwrap(), PausedProjectSettlement::Successor(id) if id == further_id));
            let mut wrong = submitted.clone();
            wrong.objective.push_str(" different");
            assert!(matches!(
                db.bind_project_successor_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    &paused_intent(&wrong),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Conflict
            ));
            assert!(matches!(
                db.bind_project_successor_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    &successor_fields,
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Settled
            ));
            let successor = further_id;
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    &successor_fields,
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Proceed
            );
            assert!(matches!(
                db.accept_managed_project_member_classified(
                    &successor,
                    "p",
                    &expected,
                    Some(&capture),
                    |_| Ok(submitted.clone())
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            assert!(matches!(
                db.accept_managed_project_member_with_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    Some(&capture),
                    Some(&explicit),
                    |_| Ok(submitted.clone())
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            assert!(matches!(
                db.accept_product_creation(&successor, &submitted)
                    .await
                    .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            assert!(matches!(
                db.accept_managed_project_member_with_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    Some(&capture),
                    Some(&successor_fields),
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Accepted(_)
            ));
            assert!(matches!(
                db.accept_managed_project_member_with_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    None,
                    Some(&successor_fields),
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Replayed(_)
            ));
            assert!(matches!(
                db.settle_managed_project_request_classified(
                    &successor,
                    "p",
                    &expected,
                    &successor_fields,
                    |_| Ok(submitted.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                PausedProjectSettlement::Accepted(_)
            ));
            assert_eq!(
                db.bind_project_successor_submission_classified(
                    &successor, "p", &expected, &explicit
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProjectSubmissionBinding::Conflict
            );
            assert!(matches!(
                db.accept_managed_project_member_with_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    None,
                    Some(&explicit),
                    |_| Ok(submitted.clone())
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
            let mut competing = submitted.clone();
            competing.objective.push_str(" different");
            assert!(matches!(
                db.accept_managed_project_member_with_submission_classified(
                    &successor,
                    "p",
                    &expected,
                    None,
                    Some(&successor_fields),
                    |_| Ok(competing),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Conflict
            ));
        }
        sqlx::query("CREATE TRIGGER reject_managed_marker BEFORE INSERT ON managed_project_members BEGIN SELECT RAISE(ABORT, 'injected'); END").execute(db.pool()).await.unwrap();
        let error = db
            .accept_managed_project_member_classified(
                "failed",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("injected"), "{error}");
        assert!(db
            .load_product_creation_job("failed")
            .await
            .unwrap()
            .is_none());
        sqlx::query("DROP TRIGGER reject_managed_marker")
            .execute(db.pool())
            .await
            .unwrap();
        let mut changed = expected.clone();
        changed[1].1.push_str("-different");
        assert!(db
            .accept_managed_project_member_classified(
                "wrong-recipe",
                "p",
                &changed,
                Some(&capture),
                |_| Ok(intent.clone())
            )
            .await
            .established()
            .unwrap()
            .is_err());
        assert!(db
            .load_product_creation_job("wrong-recipe")
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.accept_managed_project_member_classified(
                "managed",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(intent.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        assert!(matches!(
            db.accept_managed_project_member_classified(
                "mismatch",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        let mut other = intent.clone();
        other.objective.push_str(" changed");
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "mismatch",
                "p",
                &expected,
                &paused_intent(&other),
                |_| Ok(other.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "mismatch",
                "p",
                &changed,
                &paused_intent(&intent),
                |_| Ok(intent.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "mismatch",
                "other-project",
                &expected,
                &paused_intent(&intent),
                |_| Ok(intent.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let receipt_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM project_paused_settlements WHERE request_id='mismatch'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(receipt_count, 0);
        assert!(matches!(
            db.accept_managed_project_member_classified("mismatch", "p", &expected, None, |_| Ok(
                intent.clone()
            ))
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        let mut explicit_model = intent.clone();
        explicit_model.model = Some("model-m".to_string());
        assert!(matches!(
            db.accept_managed_project_member_classified(
                "model-replay",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(explicit_model.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        let mut omitted_model = paused_intent(&explicit_model);
        omitted_model.model = None;
        let first_model_settlement = db
            .settle_managed_project_request_classified(
                "model-replay",
                "p",
                &expected,
                &omitted_model,
                |_| Ok(explicit_model.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        let explicit_model_settlement = db
            .settle_managed_project_request_classified(
                "model-replay",
                "p",
                &expected,
                &paused_intent(&explicit_model),
                |_| Ok(explicit_model.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(
            first_model_settlement,
            PausedProjectSettlement::Accepted(_)
        ));
        assert!(matches!(
            explicit_model_settlement,
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "model-replay",
                "p",
                &expected,
                &paused_intent(&other),
                |_| Ok(other.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let settled = db
            .settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        let PausedProjectSettlement::Accepted(product) = settled else {
            panic!("expected acceptance")
        };
        let replay = db
            .settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(replay, PausedProjectSettlement::Accepted(id) if id == product));
        sqlx::query("INSERT INTO product_conversations (id, kind, ordinary_lifecycle) VALUES (?1, 'ordinary', 'open')")
            .bind(&product).execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE product_creation_jobs SET status='delivery_failed', published_product_id=?1, published_conversation_id='managed-fixture-transcript' WHERE request_id='managed'")
            .bind(&product).execute(db.pool()).await.unwrap();
        sqlx::query("DELETE FROM product_conversations WHERE id=?1")
            .bind(&product)
            .execute(db.pool())
            .await
            .unwrap();
        let counts: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM product_creation_retired_images WHERE request_id='managed'), (SELECT COUNT(*) FROM product_creation_job_images WHERE request_id='managed'), (SELECT COUNT(*) FROM product_creation_image_replay_identity WHERE request_id='managed')")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(counts, (1, 0, 2));
        assert!(matches!(
            db.accept_managed_project_member_classified(
                "corrupt-images",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        sqlx::query("DELETE FROM product_creation_job_images WHERE request_id='corrupt-images'")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .settle_managed_project_request_classified(
                "corrupt-images",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .is_err());
        let retired_first = db
            .accept_managed_project_member_classified(
                "retired-first",
                "p",
                &expected,
                Some(&capture),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        let ProductCreationAcceptOutcome::Accepted(retired_job) = retired_first else {
            panic!("expected acceptance")
        };
        let retired_product = retired_job.product_conversation_id.as_str().to_owned();
        sqlx::query("INSERT INTO product_conversations (id, kind, ordinary_lifecycle) VALUES (?1, 'ordinary', 'open')")
            .bind(&retired_product).execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE product_creation_jobs SET status='delivery_failed', published_product_id=?1, published_conversation_id='retired-fixture-transcript' WHERE request_id='retired-first'")
            .bind(&retired_product).execute(db.pool()).await.unwrap();
        sqlx::query("DELETE FROM product_conversations WHERE id=?1")
            .bind(&retired_product)
            .execute(db.pool())
            .await
            .unwrap();
        let counts: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM product_creation_retired_images WHERE request_id='retired-first'), (SELECT COUNT(*) FROM product_creation_job_images WHERE request_id='retired-first'), (SELECT COUNT(*) FROM product_creation_image_replay_identity WHERE request_id='retired-first')")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(counts, (1, 0, 2));
        for _ in 0..2 {
            assert!(matches!(
                db.settle_managed_project_request_classified(
                    "retired-first",
                    "p",
                    &expected,
                    &paused_intent(&intent),
                    |_| Ok(intent.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                PausedProjectSettlement::Conflict
            ));
        }
        let mut reordered_retired = intent.clone();
        reordered_retired.images.reverse();
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "retired-first",
                "p",
                &expected,
                &paused_intent(&reordered_retired),
                |_| Ok(reordered_retired.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let mut changed_retired = intent.clone();
        changed_retired.images[0].data = "Zm9v".into();
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "retired-first",
                "p",
                &expected,
                &paused_intent(&changed_retired),
                |_| Ok(changed_retired.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        let retired_image_replay = db
            .settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| Ok(intent.clone()),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(
            retired_image_replay,
            PausedProjectSettlement::Conflict
        ));
        let mut changed_image = intent.clone();
        changed_image.images[0].data.push_str("-changed");
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&changed_image),
                |_| Ok(changed_image.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "managed",
                "p",
                &changed,
                &paused_intent(&intent),
                |_| Ok(intent.clone())
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        sqlx::query("UPDATE named_project_roots SET location = location || '-changed' WHERE project_id = 'p' AND ordinal = 1").execute(db.pool()).await.unwrap();
        assert!(matches!(
            db.accept_managed_project_member_classified("managed", "p", &changed, None, |_| Ok(
                intent.clone()
            ))
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        assert!(matches!(
            db.accept_managed_project_member_classified("managed", "p", &expected, None, |_| Ok(
                intent.clone()
            ))
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        sqlx::query("UPDATE named_projects SET archived = 1 WHERE id = 'p'")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(matches!(
            db.accept_managed_project_member_classified("managed", "p", &expected, None, |_| Ok(
                intent.clone()
            ))
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        sqlx::query("UPDATE named_projects SET archived = 0 WHERE id = 'p'")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query(
            "UPDATE named_project_roots SET location = ?1 WHERE project_id = 'p' AND ordinal = 1",
        )
        .bind(&expected[1].1)
        .execute(db.pool())
        .await
        .unwrap();
        assert!(matches!(
            db.accept_project_member("unbound", "p", &intent, Some(&capture))
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        assert!(matches!(
            db.accept_managed_project_member_classified("unbound", "p", &expected, None, |_| Ok(
                intent.clone()
            ))
            .await
            .established()
            .unwrap()
            .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        // Deletion before the first settlement retains only a request-ID fence.
        sqlx::query("DELETE FROM product_creation_jobs WHERE request_id='mismatch'")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "mismatch",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| panic!("deleted request must not be resolved"),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.accept_managed_project_member_classified("mismatch", "p", &expected, None, |_| Ok(
                intent.clone()
            ),)
                .await
                .established()
                .unwrap()
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        sqlx::query("DELETE FROM product_creation_jobs WHERE request_id='managed'")
            .execute(db.pool())
            .await
            .unwrap();
        let deleted_job_replay = db
            .settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&intent),
                |_| panic!("accepted settlement replay must use its durable receipt"),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(matches!(
            deleted_job_replay,
            PausedProjectSettlement::Conflict
        ));
        assert!(matches!(
            db.settle_managed_project_request_classified(
                "managed",
                "p",
                &expected,
                &paused_intent(&other),
                |_| panic!("fingerprint mismatch must not resolve the deleted job"),
            )
            .await
            .established()
            .unwrap()
            .unwrap(),
            PausedProjectSettlement::Conflict
        ));
        assert!(
            sqlx::query("INSERT INTO product_creation_jobs(request_id) VALUES ('managed')")
                .execute(db.pool())
                .await
                .is_err()
        );
        assert!(sqlx::query("INSERT INTO project_paused_settlements(request_id,outcome,intent_fingerprint) VALUES ('invalid-accepted','accepted','fingerprint')")
            .execute(db.pool())
            .await
            .is_err());
        assert!(sqlx::query("INSERT INTO project_paused_settlements(request_id,outcome,successor_request_id,accepted_product_conversation_id,intent_fingerprint) VALUES ('invalid-successor','successor','next','product','fingerprint')")
            .execute(db.pool())
            .await
            .is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn new_project_acceptance_rejects_ambiguous_resolved_checkout_names_but_replays() {
        use std::os::unix::fs::symlink;
        let db = Database::open_in_memory().await.unwrap();
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("a/build");
        let second = temp.path().join("second");
        let distinct_shared = temp.path().join("shared");
        let ambiguous_shared = temp.path().join("b/build");
        let alias = temp.path().join("assets");
        for path in [&first, &second, &distinct_shared, &ambiguous_shared] {
            std::fs::create_dir_all(path).unwrap();
        }
        for path in [&first, &second] {
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q"])
                .arg(path)
                .status()
                .unwrap()
                .success());
        }
        symlink(&distinct_shared, &alias).unwrap();
        #[cfg(target_os = "macos")]
        let db = {
            use std::os::unix::fs::PermissionsExt;
            let parent = temp.path().canonicalize().unwrap().join("parent");
            std::fs::create_dir(&parent).unwrap();
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut db = db;
            db.external_composition_parent =
                Some(workspace_preparation::ExternalCompositionParent::observe(&parent).unwrap());
            db
        };
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('p', 'Project', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for (ordinal, kind, path) in [
            (0, "git_checkout", &first),
            (1, "git_checkout", &second),
            (2, "directory", &alias),
        ] {
            sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('p', ?1, ?2, ?3)")
                .bind(ordinal).bind(kind).bind(path.to_str().unwrap()).execute(db.pool()).await.unwrap();
        }
        let project = db.get_project_blueprint("p").await.unwrap().unwrap();
        let expected: Vec<(String, String)> = [
            ("git_checkout", &first),
            ("git_checkout", &second),
            ("directory", &alias),
        ]
        .into_iter()
        .map(|(kind, path)| (kind.to_string(), path.to_str().unwrap().to_string()))
        .collect();
        let valid = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let mut direct = intent("project", "inspect");
        direct.workspace = ProductCreationWorkspace::UseThisCheckout;
        let managed = intent("project", "inspect");
        for (id, request) in [("existing-managed", &managed), ("existing-direct", &direct)] {
            assert!(matches!(
                db.accept_managed_project_member_classified(
                    id,
                    "p",
                    &expected,
                    Some(&valid),
                    |_| Ok(request.clone())
                )
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Accepted(_)
            ));
        }
        std::fs::remove_file(&alias).unwrap();
        symlink(&ambiguous_shared, &alias).unwrap();
        let ambiguous =
            crate::project_root_observation::validate_project_capture(&project).unwrap();
        for (id, request) in [("existing-managed", &managed), ("existing-direct", &direct)] {
            assert!(matches!(
                db.accept_managed_project_member_classified(id, "p", &expected, None, |_| Ok(
                    request.clone()
                ))
                .await
                .established()
                .unwrap()
                .unwrap(),
                ProductCreationAcceptOutcome::Replayed(_)
            ));
        }
        for (id, request) in [("new-managed", &managed), ("new-direct", &direct)] {
            let error = db
                .accept_managed_project_member_classified(
                    id,
                    "p",
                    &expected,
                    Some(&ambiguous),
                    |_| Ok(request.clone()),
                )
                .await
                .established()
                .unwrap()
                .unwrap_err();
            let DbError::ProductCreationIntentInvalid(message) = error else {
                panic!("unexpected rejection: {error:?}")
            };
            assert_eq!(message, "Project checkout 1 and shared folder have the same final folder name after following links. Edit the Project to use distinct final folder names, including after following links.");
            for path in [&first, &second, &alias, &ambiguous_shared] {
                assert!(!message.contains(path.to_str().unwrap()));
            }
            assert!(db.load_product_creation_job(id).await.unwrap().is_none());
        }
        assert_eq!(
            db.get_project_blueprint("p").await.unwrap().unwrap().roots,
            project.roots
        );
        let captured: String = sqlx::query_scalar("SELECT resolved_path FROM product_creation_project_roots WHERE request_id = 'existing-direct' AND ordinal = 2").fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            std::path::Path::new(&captured),
            distinct_shared.canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn project_acceptance_rolls_back_and_replays_after_archive() {
        let db = Database::open_in_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('p', 'Project', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let git = temp.path().join("git");
        let shared = temp.path().join("shared");
        std::fs::create_dir(&git).unwrap();
        std::fs::create_dir(&shared).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&git)
            .status()
            .unwrap()
            .success());
        let git_path = git.to_str().unwrap();
        let shared_path = shared.to_str().unwrap();
        sqlx::query("INSERT INTO named_project_roots (project_id, ordinal, kind, location) VALUES ('p', 0, 'git_checkout', ?1), ('p', 1, 'directory', ?2)")
            .bind(git_path).bind(shared_path).execute(db.pool()).await.unwrap();
        let project = db.get_project_blueprint("p").await.unwrap().unwrap();
        let capture = crate::project_root_observation::validate_project_capture(&project).unwrap();
        let intent = intent("/git", "inspect");
        let mut direct = intent.clone();
        direct.workspace = ProductCreationWorkspace::UseThisCheckout;
        assert_project_direct_refused(&db, &direct, &capture).await;
        sqlx::query("CREATE TRIGGER reject_capture BEFORE INSERT ON product_creation_project_roots WHEN NEW.ordinal = 1 BEGIN SELECT RAISE(ABORT, 'injected'); END").execute(db.pool()).await.unwrap();
        assert!(db
            .accept_project_member("failed", "p", &intent, Some(&capture))
            .await
            .is_err());
        assert!(db
            .load_product_creation_job("failed")
            .await
            .unwrap()
            .is_none());
        sqlx::query("DROP TRIGGER reject_capture")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(matches!(
            db.accept_project_member("accepted", "p", &intent, Some(&capture))
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        assert_project_direct_retry_conflicts(&db, &direct).await;
        assert!(matches!(
            db.accept_project_member("cancel-first", "p", &intent, Some(&capture))
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Accepted(_)
        ));
        sqlx::query("UPDATE named_projects SET archived = 1 WHERE id = 'p'")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .accept_project_member("after-archive", "p", &intent, Some(&capture))
            .await
            .is_err());
        assert!(db
            .load_product_creation_job("after-archive")
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.accept_project_member("accepted", "p", &intent, None)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Replayed(_)
        ));
        let captured: Vec<(String, String)> = sqlx::query_as("SELECT location, resolved_path FROM product_creation_project_roots WHERE request_id = 'accepted' ORDER BY ordinal").fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            captured,
            vec![
                (
                    git_path.into(),
                    git.canonicalize().unwrap().to_str().unwrap().into()
                ),
                (
                    shared_path.into(),
                    shared.canonicalize().unwrap().to_str().unwrap().into()
                )
            ]
        );
        assert!(matches!(
            db.accept_product_creation("accepted", &intent)
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
        assert_project_root_start_retries(&db).await;
        assert_cancel_before_project_effect_admission(&db).await;
    }

    #[allow(
        clippy::too_many_lines,
        reason = "exercise reservation and admission across claim replacement"
    )]
    async fn assert_project_root_start_retries(db: &Database) {
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_project_product_creation(
                "accepted",
                "first",
                "token1",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .claim_product_creation(
                "accepted",
                "wrong",
                "token",
                now,
                chrono::Duration::minutes(10)
            )
            .await
            .unwrap()
            .is_none());
        assert!(db
            .project_root_start("accepted", 1, &claim.claim, None)
            .await
            .is_err());
        sqlx::query("CREATE TRIGGER reject_start BEFORE INSERT ON product_creation_project_root_starts BEGIN SELECT RAISE(ABORT, 'injected'); END").execute(db.pool()).await.unwrap();
        let oid = "a".repeat(40);
        assert!(db
            .project_root_start(
                "accepted",
                0,
                &claim.claim,
                Some((&oid, "main", "/reserved"))
            )
            .await
            .is_err());
        assert!(db
            .get_product_creation_resource_reservations("accepted")
            .await
            .unwrap()
            .is_empty());
        sqlx::query("DROP TRIGGER reject_start")
            .execute(db.pool())
            .await
            .unwrap();
        let start = db
            .project_root_start(
                "accepted",
                0,
                &claim.claim,
                Some((&oid, "main", "/reserved")),
            )
            .await
            .unwrap()
            .unwrap();
        let replacement = db
            .claim_project_product_creation(
                "accepted",
                "second",
                "token2",
                now + chrono::Duration::seconds(601),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .project_root_start("accepted", 0, &claim.claim, None)
            .await
            .is_err());
        let later_oid = "b".repeat(40);
        assert_eq!(
            db.project_root_start(
                "accepted",
                0,
                &replacement.claim,
                Some((&later_oid, "other", "/other"))
            )
            .await
            .unwrap()
            .unwrap(),
            start
        );
        let reservations = db
            .get_product_creation_resource_reservations("accepted")
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0].generation, replacement.claim.generation);
        db.test_set_product_creation_now(now + chrono::Duration::seconds(1202));
        assert!(!db
            .admit_project_creation_effect("accepted", 0, &replacement.claim, "expired")
            .await
            .unwrap());
        db.test_set_product_creation_now(now + chrono::Duration::seconds(602));
        assert!(!db
            .admit_project_creation_effect("accepted", 0, &claim.claim, "stale")
            .await
            .unwrap());
        let (a, b) = tokio::join!(
            db.admit_project_creation_effect("accepted", 0, &replacement.claim, "a"),
            db.admit_project_creation_effect("accepted", 0, &replacement.claim, "b"),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a, b);
        let winner = if a { "a" } else { "b" };
        let before = db
            .get_product_creation_job("accepted")
            .await
            .unwrap()
            .unwrap();
        let reservations_before = db
            .get_product_creation_resource_reservations("accepted")
            .await
            .unwrap();
        assert!(!db
            .request_product_creation_deletion("accepted", now + chrono::Duration::seconds(603))
            .await
            .unwrap());
        let after = db
            .get_product_creation_job("accepted")
            .await
            .unwrap()
            .unwrap();
        let reservations_after = db
            .get_product_creation_resource_reservations("accepted")
            .await
            .unwrap();
        assert_eq!(after.status, before.status);
        assert_eq!(after.claim_generation, before.claim_generation);
        assert_eq!(
            reservations_after[0].generation,
            reservations_before[0].generation
        );
        assert_eq!(reservations_after[0].status, reservations_before[0].status);
        assert_eq!(
            reservations_after[0].ownership_token,
            reservations_before[0].ownership_token
        );
        assert!(db
            .claim_project_product_creation(
                "accepted",
                "third",
                "third",
                now + chrono::Duration::seconds(1202),
                chrono::Duration::minutes(10)
            )
            .await
            .unwrap()
            .is_none());
        assert!(db
            .project_root_start("accepted", 0, &replacement.claim, None)
            .await
            .is_err());
        assert!(!db
            .complete_project_creation_no_effect("accepted", 0, &replacement.claim, "wrong")
            .await
            .unwrap());
        assert!(db
            .complete_project_creation_no_effect("accepted", 0, &replacement.claim, winner)
            .await
            .unwrap());
        assert_eq!(
            db.project_root_start("accepted", 0, &replacement.claim, None)
                .await
                .unwrap()
                .unwrap(),
            start
        );
        #[cfg(unix)]
        {
            assert!(db
                .admit_project_creation_effect("accepted", 0, &replacement.claim, "physical")
                .await
                .unwrap());
            let physical = ProjectCreationPhysicalEvidence {
                ownership_token: "owner",
                exact_checkout_oid: &oid,
                checkout_identity: "checkout",
                registration_identity: "registration",
                common_identity: "common",
            };
            assert!(db
                .settle_project_creation_effect(
                    "accepted",
                    0,
                    &replacement.claim,
                    "physical",
                    &physical
                )
                .await
                .unwrap());
            let before = db
                .get_product_creation_job("accepted")
                .await
                .unwrap()
                .unwrap();
            let reservations_before = db
                .get_product_creation_resource_reservations("accepted")
                .await
                .unwrap();
            assert!(!db
                .request_product_creation_deletion("accepted", now + chrono::Duration::seconds(603))
                .await
                .unwrap());
            let after = db
                .get_product_creation_job("accepted")
                .await
                .unwrap()
                .unwrap();
            let reservations_after = db
                .get_product_creation_resource_reservations("accepted")
                .await
                .unwrap();
            assert_eq!(after.status, before.status);
            assert_eq!(after.claim_generation, before.claim_generation);
            assert_eq!(
                reservations_after[0].generation,
                reservations_before[0].generation
            );
            assert_eq!(reservations_after[0].status, reservations_before[0].status);
            assert_eq!(
                reservations_after[0].ownership_token,
                reservations_before[0].ownership_token
            );
            let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_physical_evidence WHERE reservation_id = ?1").bind(&reservations_before[0].id).fetch_one(db.pool()).await.unwrap();
            assert_eq!(retained, 1);
            assert!(!db
                .test_admit_workspace_preparation("accepted", &claim.claim, "/composition")
                .await
                .unwrap());
            assert!(db
                .test_admit_workspace_preparation("accepted", &replacement.claim, "/composition")
                .await
                .unwrap());
            assert!(!db
                .test_admit_workspace_preparation("accepted", &replacement.claim, "/composition")
                .await
                .unwrap());
            let ready: Option<String> = sqlx::query_scalar("SELECT directory_identity FROM project_workspace_preparations WHERE request_id='accepted'").fetch_one(db.pool()).await.unwrap();
            assert!(ready.is_none());
            assert!(db
                .claim_project_product_creation(
                    "accepted",
                    "later",
                    "later",
                    now + chrono::Duration::seconds(1202),
                    chrono::Duration::minutes(10)
                )
                .await
                .unwrap()
                .is_none());
            assert!(db
                .cancel_product_creation("accepted", now + chrono::Duration::seconds(603))
                .await
                .unwrap());
            assert!(db
                .claim_next_product_creation_cleanup(
                    "cleanup",
                    "cleanup",
                    now + chrono::Duration::seconds(604),
                    chrono::Duration::minutes(10)
                )
                .await
                .unwrap()
                .is_none());
            assert!(!db
                .test_admit_workspace_preparation("accepted", &replacement.claim, "/different")
                .await
                .unwrap());
        }
        sqlx::query("UPDATE product_creation_resource_reservations SET status = 'cleanup_required' WHERE request_id = 'accepted'").execute(db.pool()).await.unwrap();
        assert!(db
            .project_root_start("accepted", 0, &replacement.claim, None)
            .await
            .is_err());
    }

    async fn assert_cancel_before_project_effect_admission(db: &Database) {
        let now = phoenix_time::utc_now();
        db.test_set_product_creation_now(now);
        let claimed = db
            .claim_project_product_creation(
                "cancel-first",
                "worker",
                "claim",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        db.project_root_start(
            "cancel-first",
            0,
            &claimed.claim,
            Some((&"c".repeat(40), "main", "/cancel-first")),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(db
            .cancel_product_creation("cancel-first", now)
            .await
            .unwrap());
        assert!(!db
            .admit_project_creation_effect("cancel-first", 0, &claimed.claim, "late")
            .await
            .unwrap());
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = 'cancel-first'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 0);
        assert!(db.next_product_creation_deadline().await.unwrap().is_some());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup",
                "cleanup-token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.request_id, "cancel-first");
    }

    #[tokio::test]
    async fn project_job_replacement_cannot_conflict_on_published_ids() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "replace-project").await;
        let other = staged_delivery(&db, "replacement-parents").await;
        sqlx::query("DELETE FROM product_creation_jobs WHERE request_id = 'replacement-parents'")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('replace-project', 'Project', 0)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('replace-project', 'replace-project', 'managed')")
            .execute(db.pool()).await.unwrap();
        let mut connection = db.pool().acquire().await.unwrap();
        sqlx::query("PRAGMA recursive_triggers = OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        for (request, product, conversation) in [
            (
                "replace-by-product",
                delivery.job.published_product_id.as_ref().unwrap().as_str(),
                other.job.published_conversation_id.as_deref().unwrap(),
            ),
            (
                "replace-by-conversation",
                other.job.published_product_id.as_ref().unwrap().as_str(),
                delivery.job.published_conversation_id.as_deref().unwrap(),
            ),
        ] {
            let result = sqlx::query("INSERT OR REPLACE INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, published_product_id, published_conversation_id) VALUES (?1, ?1, '/replacement', '', 'phoenix-native', 'published', 0, 0, ?2, ?3)")
                .bind(request).bind(product).bind(conversation)
                .execute(&mut *connection).await.unwrap();
            assert_eq!(result.rows_affected(), 0);
            let retained: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id = j.request_id WHERE j.request_id = 'replace-project' AND j.project_capture_required = 1)")
                .fetch_one(&mut *connection).await.unwrap();
            assert!(retained);
            let attempted: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id = ?1)",
            )
            .bind(request)
            .fetch_one(&mut *connection)
            .await
            .unwrap();
            assert!(!attempted);
        }
        sqlx::query("BEGIN")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_job_no_replacement")
            .execute(&mut *connection)
            .await
            .unwrap();
        let control = sqlx::query("INSERT OR REPLACE INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, published_product_id, published_conversation_id) VALUES ('unguarded', 'unguarded', '/replacement', '', 'phoenix-native', 'published', 0, 0, ?1, ?2)")
            .bind(delivery.job.published_product_id.as_ref().unwrap().as_str())
            .bind(other.job.published_conversation_id.as_deref().unwrap())
            .execute(&mut *connection).await.unwrap();
        assert_eq!(control.rows_affected(), 1);
        sqlx::query("ROLLBACK")
            .execute(&mut *connection)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn staged_project_cancellation_fences_and_preserves_job_identity() {
        let db = Database::open_in_memory().await.unwrap();
        let delivery = staged_delivery(&db, "project-cancel-guard").await;
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('cancel-project', 'Cancel', 0)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('project-cancel-guard', 'cancel-project', 'managed')")
            .execute(db.pool()).await.unwrap();
        // Isolate the job guard; a full workspace mapping requires physical preparation.
        sqlx::query("DROP TRIGGER project_workspace_binding_requires_complete_mapping")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE work_scopes SET project_mapping_request_id = 'project-cancel-guard' WHERE id = (SELECT work_scope_id FROM conversations WHERE id = ?1)")
            .bind(delivery.job.published_conversation_id.as_deref().unwrap())
            .execute(db.pool()).await.unwrap();

        for sql in [
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL, request_id = 'other' WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL, product_conversation_id = 'other' WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = 'other', published_conversation_id = NULL WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL, claim_generation = claim_generation WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL, claim_token = 'still-claimed' WHERE request_id = 'project-cancel-guard'",
            "UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL, status = 'delivery_failed' WHERE request_id = 'project-cancel-guard'",
        ] {
            let error = sqlx::query(sql).execute(db.pool()).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("project member job identity is immutable"),
                "{error}"
            );
        }

        let conversation = delivery.job.published_conversation_id.as_deref().unwrap();
        sqlx::query("INSERT INTO steering_acceptance_receipts (conversation_id, message_id, request_fingerprint) VALUES (?1, 'receipt', 'fingerprint')")
            .bind(conversation).execute(db.pool()).await.unwrap();
        assert!(!db
            .cancel_product_creation("project-cancel-guard", phoenix_time::utc_now())
            .await
            .unwrap());
        let error = sqlx::query("UPDATE product_creation_jobs SET status = 'cancelling', claim_generation = claim_generation + 1, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, retry_at_unix_micros = NULL, cleanup_worker_id = NULL, cleanup_token = NULL, cleanup_lease_until_unix_micros = NULL, last_error = NULL, cancelled_at_unix_micros = NULL, deletion_requested_at_unix_micros = NULL, published_product_id = NULL, published_conversation_id = NULL WHERE request_id = 'project-cancel-guard'")
            .execute(db.pool())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("project member job identity is immutable"),
            "{error}"
        );
        sqlx::query("DELETE FROM steering_acceptance_receipts WHERE conversation_id = ?1")
            .bind(conversation)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .cancel_product_creation("project-cancel-guard", phoenix_time::utc_now())
            .await
            .unwrap());
        let result: (String, i64, Option<String>, Option<String>) = sqlx::query_as("SELECT status, claim_generation, published_product_id, published_conversation_id FROM product_creation_jobs WHERE request_id = 'project-cancel-guard'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            result,
            (
                "cancelling".into(),
                delivery.claim.generation + 1,
                None,
                None
            )
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn migration_241_reserves_existing_pending_managed_attempts() {
        let db = Database::open_in_memory_prefix_for_test(240).await.unwrap();
        let now = phoenix_time::utc_now();
        let future_lease = (now + chrono::Duration::hours(1)).timestamp_micros();
        for request in [
            "upgrade-pending-one",
            "upgrade-pending-four",
            "upgrade-scheduled-four",
        ] {
            let product = format!("product-{request}");
            let conversation = format!("conversation-{request}");
            let scope = format!("scope-{request}");
            sqlx::query("INSERT INTO work_scopes (id, authority_kind, environment_kind, cwd, created_at, updated_at) VALUES (?1, 'work', 'unowned_cwd', '/repo/a', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z')")
                .bind(&scope).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO product_conversations (id, kind, ordinary_lifecycle) VALUES (?1, 'ordinary', 'open')")
                .bind(&product).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO conversations (id, product_conversation_id, work_scope_id, runtime_role, user_initiated, archived, state_updated_at, created_at, updated_at) VALUES (?1, ?2, ?3, 'user', 1, 1, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z')")
                .bind(&conversation).bind(&product).bind(&scope).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros, published_product_id, published_conversation_id, provisioning_stage) VALUES (?1, ?2, '/repo/a', 'inspect repository', 'phoenix-native', 'delivery_pending', 0, 0, 1, 'worker', 'token', ?4, ?2, ?3, 'bootstrap_initial_turn')")
                .bind(request).bind(&product).bind(&conversation).bind(future_lease).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES (?1, ?1, 0)")
                .bind(request)
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES (?1, ?1, 'managed')")
                .bind(request).execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO managed_project_members (request_id) VALUES (?1)")
                .bind(request)
                .execute(db.pool())
                .await
                .unwrap();
            let count = if request.ends_with("four") { 4 } else { 1 };
            sqlx::query("UPDATE product_creation_jobs SET delivery_attempt_count = ?1 WHERE request_id = ?2")
                .bind(count).bind(request).execute(db.pool()).await.unwrap();
            if request == "upgrade-scheduled-four" {
                sqlx::query("UPDATE product_creation_jobs SET claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, delivery_retry_at_unix_micros = 0 WHERE request_id = ?1")
                    .bind(request).execute(db.pool()).await.unwrap();
            }
        }
        assert_eq!(
            crate::migrations::run_pending_migrations(db.pool())
                .await
                .unwrap() as usize,
            crate::migrations::migration_identities()
                .filter(|(version, _)| *version > 240)
                .count()
        );
        let rows: Vec<(String, String, i64)> = sqlx::query_as("SELECT m.request_id, m.delivery_claim_state, j.delivery_attempt_count FROM managed_project_members m JOIN product_creation_jobs j ON j.request_id=m.request_id ORDER BY m.request_id")
            .fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            rows,
            vec![
                ("upgrade-pending-four".into(), "delivery".into(), 4),
                ("upgrade-pending-one".into(), "delivery".into(), 1),
                ("upgrade-scheduled-four".into(), "unstarted".into(), 4)
            ]
        );
        assert_eq!(
            crate::migrations::run_pending_migrations(db.pool())
                .await
                .unwrap(),
            0
        );
        db.test_set_product_creation_now(now);
        let claimed = db
            .claim_next_product_creation_delivery(
                "worker",
                "upgraded",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.job.request_id, "upgrade-scheduled-four");
        assert_eq!(claimed.job.delivery_attempt_count, 4);
        assert!(!db
            .managed_delivery_reconciliation_only(&claimed)
            .await
            .unwrap());
        let after_expiry = claimed.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(after_expiry);
        let reconciliation = db
            .claim_next_product_creation_delivery(
                "worker",
                "after-upgrade",
                after_expiry,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reconciliation.job.request_id, "upgrade-scheduled-four");
        assert!(db
            .managed_delivery_reconciliation_only(&reconciliation)
            .await
            .unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn managed_delivery_claim_reserves_budget_even_when_retry_write_never_happens() {
        use sqlx::Connection;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("retry-lock.sqlite");
        let mut db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(std::time::Duration::from_millis(1));
        db.pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let mut writer = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        let staged = staged_delivery(&db, "managed-claim-budget").await;
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('managed-claim-budget-project', 'Managed', 0)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('managed-claim-budget', 'managed-claim-budget-project', 'managed')")
            .execute(db.pool()).await.unwrap();
        sqlx::query(
            "INSERT INTO managed_project_members (request_id) VALUES ('managed-claim-budget')",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut now = staged.claim.lease_until - chrono::Duration::seconds(1);
        let mut previous = None;
        for expected in 1..=4 {
            db.test_set_product_creation_now(now);
            let after_begin = if expected == 1 {
                now + chrono::Duration::minutes(1)
            } else {
                now
            };
            let claimed = db
                .claim_next_product_creation_delivery_inner(
                    "worker",
                    &format!("token-{expected}"),
                    now,
                    chrono::Duration::seconds(30),
                    true,
                    || db.test_set_product_creation_now(after_begin),
                )
                .await
                .unwrap()
                .unwrap();
            now = after_begin;
            assert_eq!(
                claimed.claim.lease_until.timestamp_micros(),
                (now + chrono::Duration::seconds(30)).timestamp_micros()
            );
            assert_eq!(claimed.job.delivery_attempt_count, expected);
            assert!(!db
                .managed_delivery_reconciliation_only(&claimed)
                .await
                .unwrap());
            db.test_set_product_creation_now(claimed.claim.lease_until);
            assert!(!db
                .schedule_product_creation_delivery_retry(
                    "managed-claim-budget",
                    &claimed.claim,
                    "expired",
                    now,
                )
                .await
                .unwrap());
            db.test_set_product_creation_now(now);
            if expected == 1 {
                assert!(!db
                    .schedule_product_creation_delivery_retry_inner(
                        "managed-claim-budget",
                        &claimed.claim,
                        "expired after transaction acquisition",
                        now,
                        || db.test_set_product_creation_now(claimed.claim.lease_until),
                        || {},
                    )
                    .await
                    .unwrap());
                db.test_set_product_creation_now(now);
                assert!(!db
                    .schedule_product_creation_delivery_retry_inner(
                        "managed-claim-budget",
                        &claimed.claim,
                        "expired before retry update",
                        now,
                        || {},
                        || db.test_set_product_creation_now(claimed.claim.lease_until),
                    )
                    .await
                    .unwrap());
                db.test_set_product_creation_now(now);
            }
            if expected < 4 {
                sqlx::query("BEGIN IMMEDIATE")
                    .execute(&mut writer)
                    .await
                    .unwrap();
                let error = db
                    .schedule_product_creation_delivery_retry(
                        "managed-claim-budget",
                        &claimed.claim,
                        "busy",
                        now,
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, DbError::Sqlx(sqlx::Error::Database(ref e)) if e.code().as_deref() == Some("5"))
                );
                sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
                let persisted = db
                    .get_product_creation_job("managed-claim-budget")
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(persisted.delivery_attempt_count, expected);
                assert_eq!(persisted.claim_generation, claimed.claim.generation);
            }
            if let Some(stale) = previous {
                assert!(!db
                    .schedule_product_creation_delivery_retry(
                        "managed-claim-budget",
                        &stale,
                        "stale",
                        now,
                    )
                    .await
                    .unwrap());
            }
            now = claimed.claim.lease_until + chrono::Duration::seconds(1);
            previous = Some(claimed.claim);
        }
        db.test_set_product_creation_now(now);
        let reconciliation = db
            .claim_next_product_creation_delivery(
                "worker",
                "reconcile",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reconciliation.job.delivery_attempt_count, 4);
        assert!(db
            .managed_delivery_reconciliation_only(&reconciliation)
            .await
            .unwrap());
        let mut stale = reconciliation.clone();
        stale.claim = previous.unwrap();
        assert_eq!(
            db.settle_exhausted_managed_delivery(&stale).await.unwrap(),
            ManagedDeliverySettlement::ClaimLost
        );
        assert_eq!(
            db.settle_exhausted_managed_delivery(&reconciliation)
                .await
                .unwrap(),
            ManagedDeliverySettlement::Ambiguous
        );
        let job = db
            .get_product_creation_job("managed-claim-budget")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "delivery_failed");
        assert!(!db
            .retry_failed_product_creation_delivery("managed-claim-budget")
            .await
            .unwrap());
        assert!(!db
            .product_creation_delivery_retryable("managed-claim-budget")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn disabled_managed_delivery_still_claims_exhausted_reconciliation() {
        let db = Database::open_in_memory().await.unwrap();
        let staged = staged_delivery(&db, "disabled-reconcile").await;
        sqlx::query("INSERT INTO named_projects (id, name, created_at_us) VALUES ('disabled-reconcile-project', 'Disabled', 0)")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('disabled-reconcile', 'disabled-reconcile-project', 'managed')")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO managed_project_members (request_id, delivery_claim_state) VALUES ('disabled-reconcile', 'delivery')")
            .execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE product_creation_jobs SET delivery_attempt_count = 4 WHERE request_id = 'disabled-reconcile'")
            .execute(db.pool()).await.unwrap();
        let after = staged.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(after);
        assert!(db
            .next_product_creation_deadline_with_managed(false)
            .await
            .unwrap()
            .is_some());
        let claimed = db
            .claim_next_product_creation_delivery_with_managed(
                "worker",
                "reconcile",
                after,
                chrono::Duration::minutes(1),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.job.request_id, "disabled-reconcile");
        assert_eq!(claimed.job.delivery_attempt_count, 4);
        let state: String = sqlx::query_scalar("SELECT delivery_claim_state FROM managed_project_members WHERE request_id = 'disabled-reconcile'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(state, "reconcile");
    }

    async fn assert_disabled_managed_delivery(db: &Database, after: DateTime<Utc>) {
        assert!(db
            .next_product_creation_deadline_with_managed(false)
            .await
            .unwrap()
            .is_none());
        assert!(db
            .claim_next_product_creation_delivery_with_managed(
                "worker",
                "disabled",
                after,
                chrono::Duration::minutes(1),
                false
            )
            .await
            .unwrap()
            .is_none());
    }

    async fn assert_disabled_managed_retry(db: &Database) {
        assert!(!db
            .product_creation_delivery_retryable_with_managed("inert-project", false)
            .await
            .unwrap());
        assert!(!db
            .retry_failed_product_creation_delivery_with_managed("inert-project", false)
            .await
            .unwrap());
        let disabled = db
            .list_product_creation_recovery_jobs_with_managed(None, false)
            .await
            .unwrap();
        assert!(
            !disabled
                .iter()
                .find(|row| row.request_id == "inert-project")
                .unwrap()
                .delivery_retryable
        );
    }

    async fn assert_disabled_managed_provisioning(db: &Database, now: DateTime<Utc>) {
        assert!(db
            .next_product_creation_deadline_with_managed(false)
            .await
            .unwrap()
            .is_none());
        assert!(db
            .claim_next_product_creation_with_managed(
                "worker",
                "disabled",
                now,
                chrono::Duration::seconds(30),
                false
            )
            .await
            .unwrap()
            .is_none());
        db.accept_product_creation("ordinary-before-managed", &intent("/ordinary", "inspect"))
            .await
            .unwrap();
        let ordinary = db
            .claim_next_product_creation_with_managed(
                "worker",
                "ordinary",
                now,
                chrono::Duration::seconds(30),
                false,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ordinary.job.request_id, "ordinary-before-managed");
    }

    #[tokio::test]
    async fn managed_project_delivery_progresses_but_unbound_project_delivery_is_inert() {
        let db = Database::open_in_memory().await.unwrap();
        let project = staged_delivery(&db, "inert-project").await;
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('inert', 'Inert', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('inert-project', 'inert', 'managed')")
            .execute(db.pool()).await.unwrap();
        staged_delivery(&db, "unbound-project").await;
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('unbound', 'Unbound', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('unbound-project', 'unbound', 'managed')")
            .execute(db.pool()).await.unwrap();
        let after = project.claim.lease_until + chrono::Duration::seconds(1);
        assert!(db.next_product_creation_deadline().await.unwrap().is_none());
        assert!(db
            .claim_next_product_creation_delivery(
                "worker",
                "token",
                after,
                chrono::Duration::minutes(1)
            )
            .await
            .unwrap()
            .is_none());
        sqlx::query("INSERT INTO managed_project_members (request_id) VALUES ('inert-project')")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db.next_product_creation_deadline().await.unwrap().is_some());
        db.test_set_product_creation_now(after);
        assert_disabled_managed_delivery(&db, after).await;
        db.product_creation_test_now.lock().unwrap().now = None;
        let ordinary = staged_delivery(&db, "ordinary-control").await;
        let ordinary_after = ordinary.claim.lease_until + chrono::Duration::seconds(1);
        db.test_set_product_creation_now(after);
        let managed = db
            .claim_next_product_creation_delivery(
                "worker",
                "managed-token",
                after,
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(managed.job.request_id, "inert-project");
        assert!(db.next_product_creation_deadline().await.unwrap().is_some());
        let claim = db
            .claim_next_product_creation_delivery(
                "worker",
                "token",
                ordinary_after,
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.job.request_id, "ordinary-control");
        sqlx::query("UPDATE product_creation_jobs SET status = 'delivery_failed', delivery_retry_at_unix_micros = NULL, claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL WHERE request_id IN ('inert-project', 'unbound-project')")
            .execute(db.pool()).await.unwrap();
        assert_disabled_managed_retry(&db).await;
        let recovery = db.list_product_creation_recovery_jobs(None).await.unwrap();
        assert!(
            recovery
                .iter()
                .find(|row| row.request_id == "inert-project")
                .unwrap()
                .delivery_retryable
        );
        assert!(
            !recovery
                .iter()
                .find(|row| row.request_id == "unbound-project")
                .unwrap()
                .delivery_retryable
        );
        assert!(db
            .product_creation_delivery_retryable("inert-project")
            .await
            .unwrap());
        assert!(db
            .retry_failed_product_creation_delivery("inert-project")
            .await
            .unwrap());
        assert!(!db
            .product_creation_delivery_retryable("unbound-project")
            .await
            .unwrap());
        assert!(!db
            .retry_failed_product_creation_delivery("unbound-project")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn managed_project_jobs_are_eligible_but_unbound_project_jobs_are_not() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("project-request", &intent("/repo/project", "inspect"))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO named_projects (id, name, created_at_us) VALUES ('project', 'Project', 0)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('project-request', 'project', 'managed')")
            .execute(db.pool()).await.unwrap();
        let now = phoenix_time::utc_now();
        assert!(db
            .claim_product_creation(
                "project-request",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30)
            )
            .await
            .unwrap()
            .is_none());
        assert!(db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .is_none());
        assert!(db.next_product_creation_deadline().await.unwrap().is_none());
        db.accept_product_creation("managed-request", &intent("/repo/managed", "inspect"))
            .await
            .unwrap();
        sqlx::query("INSERT INTO product_creation_projects (request_id, project_id, git_policy) VALUES ('managed-request', 'project', 'managed')")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO managed_project_members (request_id) VALUES ('managed-request')")
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db.next_product_creation_deadline().await.unwrap().is_some());
        assert_disabled_managed_provisioning(&db, now).await;
        let managed = db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(managed.job.request_id, "managed-request");
        db.accept_product_creation("ordinary-request", &intent("/repo/ordinary", "inspect"))
            .await
            .unwrap();
        let ordinary = db
            .claim_next_product_creation(
                "worker",
                "ordinary-token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ordinary.job.request_id, "ordinary-request");
        assert!(db
            .claim_product_creation(
                "project-request",
                "worker",
                "unbound-token",
                now,
                chrono::Duration::seconds(30)
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn accepted_jobs_and_expired_claims_have_durable_scheduler_deadlines() {
        let db = Database::open_in_memory().await.unwrap();
        assert!(db.next_product_creation_deadline().await.unwrap().is_none());
        db.accept_product_creation("deadline-request", &intent("/repo/deadline", "inspect"))
            .await
            .unwrap();
        let accepted = db
            .get_product_creation_job("deadline-request")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.next_product_creation_deadline().await.unwrap(),
            Some(accepted.accepted_at)
        );
        let expired_at =
            DateTime::from_timestamp_micros(phoenix_time::utc_now().timestamp_micros()).unwrap()
                - chrono::Duration::seconds(1);
        let old = db
            .claim_product_creation(
                "deadline-request",
                "old-worker",
                "old-token",
                expired_at - chrono::Duration::seconds(30),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.next_product_creation_deadline().await.unwrap(),
            Some(expired_at)
        );
        let recovered = db
            .claim_next_product_creation(
                "recovery-worker",
                "recovery-token",
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered.job.request_id, accepted.request_id);
        assert!(recovered.claim.generation > old.claim.generation);
        assert_eq!(
            recovered.job.product_conversation_id,
            accepted.product_conversation_id
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn provisioning_stage_is_relational_claim_fenced_and_retained_on_failure() {
        use ProductCreationProvisioningStage as Stage;
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("stage-request", &intent("/repo/stage", "inspect"))
            .await
            .unwrap();
        let accepted = db
            .get_product_creation_job("stage-request")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            accepted.provisioning_stage,
            ProductCreationProvisioningStage::ValidateIntent
        );
        assert_eq!(accepted.stage_updated_at, accepted.accepted_at);
        let now =
            DateTime::from_timestamp_micros(phoenix_time::utc_now().timestamp_micros()).unwrap();
        let claimed = db
            .claim_product_creation(
                "stage-request",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let mut stale = claimed.claim.clone();
        stale.generation += 1;
        assert!(!db
            .advance_product_creation_provisioning_stage(
                "stage-request",
                &stale,
                ProductCreationProvisioningStage::ResolveRepository,
            )
            .await
            .unwrap());
        for stage in [Stage::ResolveStartingPin, Stage::CommitMetadata] {
            assert!(!db
                .advance_product_creation_provisioning_stage("stage-request", &claimed.claim, stage)
                .await
                .unwrap());
        }
        assert_eq!(
            db.get_product_creation_job("stage-request")
                .await
                .unwrap()
                .unwrap(),
            claimed.job,
        );
        for stage in [Stage::ResolveRepository, Stage::ResolveStartingPin] {
            assert!(db
                .advance_product_creation_provisioning_stage("stage-request", &claimed.claim, stage)
                .await
                .unwrap());
        }
        let advanced = db
            .get_product_creation_job("stage-request")
            .await
            .unwrap()
            .unwrap();
        assert!(advanced.stage_updated_at >= accepted.stage_updated_at);
        assert!(!db
            .advance_product_creation_provisioning_stage(
                "stage-request",
                &claimed.claim,
                Stage::ResolveRepository,
            )
            .await
            .unwrap());
        assert!(db
            .advance_product_creation_provisioning_stage(
                "stage-request",
                &claimed.claim,
                Stage::ResolveStartingPin,
            )
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("stage-request")
                .await
                .unwrap()
                .unwrap(),
            advanced,
        );
        assert!(db
            .schedule_product_creation_retry("stage-request", &claimed.claim, "fetch failed", now)
            .await
            .unwrap());
        let failed = db
            .get_product_creation_job("stage-request")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            failed.provisioning_stage,
            ProductCreationProvisioningStage::ResolveStartingPin
        );
        assert_eq!(failed.stage_updated_at, advanced.stage_updated_at);
        assert_eq!(failed.last_error.as_deref(), Some("fetch failed"));
        for statement in [
            "UPDATE product_creation_jobs SET provisioning_stage = 'invented' WHERE request_id = 'stage-request'",
            "UPDATE product_creation_jobs SET provisioning_stage = NULL WHERE request_id = 'stage-request'",
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = 'not-a-timestamp' WHERE request_id = 'stage-request'",
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = -1 WHERE request_id = 'stage-request'",
        ] {
            assert!(sqlx::query(statement).execute(db.pool()).await.is_err());
        }
    }

    #[tokio::test]
    async fn stage_advancement_rejects_expired_unreplaced_claim_and_future_stage_timestamp() {
        use ProductCreationProvisioningStage as Stage;
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("stage-clock", &intent("/repo/stage", "inspect"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claimed = db
            .claim_product_creation(
                "stage-clock",
                "worker",
                "token",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let future = now + chrono::Duration::minutes(1);
        sqlx::query(
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = ?1
             WHERE request_id = 'stage-clock'",
        )
        .bind(future.timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        let before = db
            .get_product_creation_job("stage-clock")
            .await
            .unwrap()
            .unwrap();
        assert!(!db
            .advance_product_creation_provisioning_stage(
                "stage-clock",
                &claimed.claim,
                Stage::ResolveRepository
            )
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("stage-clock")
                .await
                .unwrap()
                .unwrap(),
            before
        );
        sqlx::query(
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = ?1,
                 claim_lease_until_unix_micros = ?2 WHERE request_id = 'stage-clock'",
        )
        .bind(claimed.job.stage_updated_at.timestamp_micros())
        .bind((now - chrono::Duration::seconds(1)).timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        let expired = db
            .get_product_creation_job("stage-clock")
            .await
            .unwrap()
            .unwrap();
        for stage in [Stage::ValidateIntent, Stage::ResolveRepository] {
            assert!(!db
                .advance_product_creation_provisioning_stage("stage-clock", &claimed.claim, stage)
                .await
                .unwrap());
        }
        assert_eq!(
            db.get_product_creation_job("stage-clock")
                .await
                .unwrap()
                .unwrap(),
            expired
        );
        assert_eq!(expired.claim_generation, claimed.claim.generation);
    }

    #[tokio::test]
    async fn publication_allocates_duplicate_human_names_without_publishing_input_slugs() {
        let db = Database::open_in_memory().await.unwrap();
        for (request, expected) in [("name-one", "über-東京"), ("name-two", "über-東京-2")] {
            db.accept_product_creation(request, &intent("/tmp", "name projection"))
                .await
                .unwrap();
            let claimed = db
                .claim_product_creation(
                    request,
                    "worker",
                    "token",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            advance_to_metadata(&db, request, &claimed.claim).await;
            let mut conversation = published_conversation(
                request,
                claimed.job.product_conversation_id.clone(),
                WorkScopeId::new(),
                "/tmp",
            );
            conversation.title = Some("  Über 東京  ".to_string());
            conversation.slug = Some("unrelated-input-slug".to_string());
            let published = db
                .publish_product_creation_atomically(&ProductCreationPublishInput {
                    request_id: request.to_string(),
                    claim: claimed.claim,
                    conversation,
                    authority_kind: AuthorityKind::Direct,
                    environment: EnvironmentContext::UnownedCwd {
                        cwd: "/tmp".to_string(),
                    },
                    git_publication: None,
                })
                .await
                .unwrap();
            assert!(published);
            let stored = db.get_conversation(request).await.unwrap();
            assert_eq!(stored.title.as_deref(), Some("Über 東京"));
            assert_eq!(stored.slug.as_deref(), Some(expected));
            assert_eq!(
                stored.product_conversation_id,
                claimed.job.product_conversation_id
            );
        }
    }

    #[tokio::test]
    async fn pending_product_identity_is_reserved_from_conversation_routes_until_publication() {
        let db = Database::open_in_memory().await.unwrap();
        let existing = db
            .create_conversation("existing-route", "existing", "/tmp", true, None, None)
            .await
            .unwrap();
        let accepted = db
            .accept_product_creation("reserved-route", &intent("/tmp", "reserve route"))
            .await
            .unwrap();
        let ProductCreationAcceptOutcome::Accepted(accepted) = accepted else {
            panic!("new creation should be accepted");
        };
        let reserved_slug = accepted.product_conversation_id.to_string();

        db.set_ordinary_product_conversation_title(&existing.id, &reserved_slug)
            .await
            .unwrap();
        let renamed = db.get_conversation(&existing.id).await.unwrap();
        let expected_existing_slug = format!("{reserved_slug}-2");
        assert_eq!(renamed.title.as_deref(), Some(reserved_slug.as_str()));
        assert_eq!(
            renamed.slug.as_deref(),
            Some(expected_existing_slug.as_str())
        );

        let claimed = db
            .claim_product_creation(
                "reserved-route",
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "reserved-route", &claimed.claim).await;
        let scope = WorkScopeId::new();
        let published = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "reserved-route".to_string(),
                claim: claimed.claim,
                conversation: published_conversation(
                    "reserved-conversation",
                    accepted.product_conversation_id.clone(),
                    scope.clone(),
                    "/tmp",
                ),
                authority_kind: AuthorityKind::Direct,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/tmp".to_string(),
                },
                git_publication: None,
            })
            .await
            .unwrap();
        assert!(published);

        let existing_after = db.get_conversation(&existing.id).await.unwrap();
        assert_eq!(
            existing_after.slug.as_deref(),
            Some(expected_existing_slug.as_str())
        );
        assert_eq!(
            db.resolve_ordinary_product_conversation(&expected_existing_slug)
                .await
                .unwrap()
                .product_conversation_id,
            existing.product_conversation_id
        );
        assert!(db
            .resolve_ordinary_product_conversation(&reserved_slug)
            .await
            .is_err());
        sqlx::query(
            "UPDATE product_creation_jobs SET status = 'published',
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL,
                 delivery_retry_at_unix_micros = NULL, provisioning_stage = 'finalize_publication'
             WHERE request_id = 'reserved-route' AND status = 'delivery_pending'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(
            db.resolve_ordinary_product_conversation(&reserved_slug)
                .await
                .unwrap()
                .product_conversation_id,
            accepted.product_conversation_id
        );
        let owner: (String, String) = sqlx::query_as(
            "SELECT product_conversation_id, work_scope_id FROM product_conversation_work_scopes WHERE product_conversation_id = ?1",
        )
        .bind(accepted.product_conversation_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(owner.0, accepted.product_conversation_id.to_string());
        assert_eq!(owner.1, scope.to_string());
    }

    #[tokio::test]
    async fn publication_requires_metadata_predecessor_and_monotonic_stage_timestamp() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("stage-publish", &intent("/repo/direct", "inspect"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "stage-publish",
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let input = ProductCreationPublishInput {
            request_id: "stage-publish".to_string(),
            claim: claimed.claim.clone(),
            conversation: published_conversation(
                "stage-published-conversation",
                claimed.job.product_conversation_id.clone(),
                WorkScopeId::new(),
                "/repo/direct",
            ),
            authority_kind: AuthorityKind::Direct,
            environment: EnvironmentContext::UnownedCwd {
                cwd: "/repo/direct".to_string(),
            },
            git_publication: None,
        };
        assert!(!db
            .publish_product_creation_atomically(&input)
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("stage-publish")
                .await
                .unwrap()
                .unwrap(),
            claimed.job
        );
        advance_to_metadata(&db, "stage-publish", &claimed.claim).await;
        assert!(!db
            .advance_product_creation_provisioning_stage(
                "stage-publish",
                &claimed.claim,
                ProductCreationProvisioningStage::BootstrapInitialTurn,
            )
            .await
            .unwrap());
        let ready = db
            .get_product_creation_job("stage-publish")
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = ?1
             WHERE request_id = 'stage-publish'",
        )
        .bind((phoenix_time::utc_now() + chrono::Duration::minutes(1)).timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        assert!(!db
            .publish_product_creation_atomically(&input)
            .await
            .unwrap());
        sqlx::query(
            "UPDATE product_creation_jobs SET stage_updated_at_unix_micros = ?1
             WHERE request_id = 'stage-publish'",
        )
        .bind(ready.stage_updated_at.timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        assert!(db
            .publish_product_creation_atomically(&input)
            .await
            .unwrap());
        let published = db
            .get_product_creation_job("stage-publish")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            published.provisioning_stage,
            ProductCreationProvisioningStage::BootstrapInitialTurn
        );
        assert!(published.stage_updated_at >= ready.stage_updated_at);
        assert!(!db
            .advance_product_creation_provisioning_stage(
                "stage-publish",
                &claimed.claim,
                ProductCreationProvisioningStage::FinalizePublication,
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn replaced_or_cancelled_claim_cannot_publish_late_results_or_advance_stage() {
        let db = Database::open_in_memory().await.unwrap();
        for cancelled in [false, true] {
            let request_id = if cancelled {
                "cancelled-late"
            } else {
                "replaced-late"
            };
            db.accept_product_creation(request_id, &intent("/repo/late", "inspect"))
                .await
                .unwrap();
            let now = DateTime::from_timestamp_micros(phoenix_time::utc_now().timestamp_micros())
                .unwrap();
            let old = db
                .claim_product_creation(
                    request_id,
                    "old-worker",
                    "old-token",
                    now - chrono::Duration::seconds(60),
                    chrono::Duration::seconds(30),
                )
                .await
                .unwrap()
                .unwrap();
            let current = db
                .claim_product_creation(
                    request_id,
                    "current-worker",
                    "current-token",
                    now,
                    chrono::Duration::seconds(30),
                )
                .await
                .unwrap()
                .unwrap();
            if cancelled {
                assert!(db.cancel_product_creation(request_id, now).await.unwrap());
            }
            let claim = if cancelled {
                &current.claim
            } else {
                &old.claim
            };
            let before = db
                .get_product_creation_job(request_id)
                .await
                .unwrap()
                .unwrap();
            assert!(!db
                .advance_product_creation_provisioning_stage(
                    request_id,
                    claim,
                    ProductCreationProvisioningStage::ResolveRepository,
                )
                .await
                .unwrap());
            let scope = WorkScopeId::new();
            let input = ProductCreationPublishInput {
                request_id: request_id.to_string(),
                claim: claim.clone(),
                conversation: published_conversation(
                    request_id,
                    before.product_conversation_id.clone(),
                    scope.clone(),
                    "/repo/late",
                ),
                authority_kind: AuthorityKind::Direct,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/late".to_string(),
                },
                git_publication: None,
            };
            assert!(!db
                .publish_product_creation_atomically(&input)
                .await
                .unwrap());
            assert_eq!(
                db.get_product_creation_job(request_id)
                    .await
                    .unwrap()
                    .unwrap(),
                before
            );
            let conversation_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id = ?1")
                    .bind(request_id)
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(conversation_count, 0, "late result inserted a conversation");
            let scope_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes WHERE id = ?1")
                    .bind(scope.as_str())
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(scope_count, 0, "late result inserted a work scope");
        }
    }

    #[tokio::test]
    async fn creation_origin_survives_storage_and_historical_replay() {
        let db = Database::open_in_memory().await.unwrap();
        let api = intent("/repo/origin", "objective");
        db.accept_product_creation("origin-request", &api)
            .await
            .unwrap();
        assert_eq!(
            db.get_product_creation_job("origin-request")
                .await
                .unwrap()
                .unwrap()
                .intent
                .origin,
            ProductCreationOrigin::UserApi
        );
        sqlx::query("UPDATE product_creation_jobs SET objective_origin = 'unknown_historical' WHERE request_id = 'origin-request'").execute(db.pool()).await.unwrap();
        let replay = db
            .accept_product_creation("origin-request", &api)
            .await
            .unwrap();
        let ProductCreationAcceptOutcome::Replayed(job) = replay else {
            panic!("expected historical replay")
        };
        assert_eq!(job.intent.origin, ProductCreationOrigin::UnknownHistorical);
        assert_eq!(
            job.intent.origin.input_origin(),
            phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical
        );
    }

    #[tokio::test]
    async fn internal_creation_replays_new_locator_and_retains_first_source() {
        use phoenix_core::domain::db_schema::SourceToolCall;
        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let product_conversation_id = coordinator.product_conversation_id;
        let mut accepted_intent = intent("/repo/origin", "objective");
        accepted_intent.origin = ProductCreationOrigin::InternalConversation {
            source_instance_id: db.instance_id().await.unwrap(),
            product_conversation_id: product_conversation_id.clone(),
            transcript_id: coordinator.id.clone(),
            source_call: SourceToolCall {
                message_id: "message-a".to_string(),
                tool_use_id: "call-a".to_string(),
            },
        };
        db.accept_product_creation_resolved("internal-origin", Some(&coordinator.id), |_| {
            Ok(accepted_intent.clone())
        })
        .await
        .unwrap();

        let mut replay_intent = accepted_intent.clone();
        replay_intent.origin = ProductCreationOrigin::InternalConversation {
            source_instance_id: db.instance_id().await.unwrap(),
            product_conversation_id,
            transcript_id: coordinator.id.clone(),
            source_call: SourceToolCall {
                message_id: "message-b".to_string(),
                tool_use_id: "call-b".to_string(),
            },
        };
        let ProductCreationAcceptOutcome::Replayed(job) = db
            .accept_product_creation_resolved("internal-origin", Some(&coordinator.id), |_| {
                Ok(replay_intent.clone())
            })
            .await
            .unwrap()
        else {
            panic!("same-owner retry with a new call locator must replay")
        };
        assert_eq!(job.intent, accepted_intent);
        assert_eq!(
            job.intent.origin.input_origin(),
            accepted_intent.origin.input_origin()
        );
        for field in ["instance", "product", "transcript"] {
            let mut changed_owner = replay_intent.clone();
            let ProductCreationOrigin::InternalConversation {
                source_instance_id,
                product_conversation_id,
                transcript_id,
                ..
            } = &mut changed_owner.origin
            else {
                unreachable!()
            };
            match field {
                "instance" => *source_instance_id = InstanceId::new(),
                "product" => *product_conversation_id = ProductConversationId::new(),
                "transcript" => *transcript_id = "different-transcript".into(),
                _ => unreachable!(),
            }
            assert!(
                matches!(
                    db.accept_product_creation_resolved(
                        "internal-origin",
                        Some(&coordinator.id),
                        |_| { Ok(changed_owner.clone()) }
                    )
                    .await
                    .unwrap(),
                    ProductCreationAcceptOutcome::Conflict
                ),
                "changed {field} must conflict"
            );
        }
        let stored = db
            .get_product_creation_job("internal-origin")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.product_conversation_id, job.product_conversation_id);
        assert_eq!(stored.intent, accepted_intent);
    }

    #[tokio::test]
    async fn internal_creation_requires_trusted_current_coordinator_admission() {
        use phoenix_core::domain::db_schema::SourceToolCall;
        let db = Database::open_in_memory().await.unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let mut candidate = intent("/repo/origin", "objective");
        candidate.origin = ProductCreationOrigin::InternalConversation {
            source_instance_id: db.instance_id().await.unwrap(),
            product_conversation_id: coordinator.product_conversation_id,
            transcript_id: coordinator.id.clone(),
            source_call: SourceToolCall {
                message_id: "message".into(),
                tool_use_id: "call".into(),
            },
        };
        assert!(matches!(
            db.accept_product_creation("untrusted-origin", &candidate)
                .await,
            Err(DbError::CurrentCoordinatorRequired)
        ));
        assert!(matches!(
            db.accept_product_creation_resolved("wrong-head-origin", Some("not-current"), |_| Ok(
                candidate.clone()
            ))
            .await,
            Err(DbError::CurrentCoordinatorRequired)
        ));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs WHERE request_id IN ('untrusted-origin', 'wrong-head-origin')")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn resolved_acceptance_uses_existing_job_before_candidate_validation() {
        let db = Database::open_in_memory().await.unwrap();
        let original = intent("/repo/origin", "objective");
        db.accept_product_creation("resolved-winner", &original)
            .await
            .unwrap();
        let mut resolver_saw_job = false;
        let result = db
            .accept_product_creation_resolved("resolved-winner", None, |existing| {
                let ProductCreationResolution::Existing(existing) = existing else {
                    panic!("durable winner is provided to resolver");
                };
                resolver_saw_job = true;
                let mut unvalidated = existing.intent.live_intent().unwrap();
                unvalidated.cwd.clear();
                Ok(unvalidated)
            })
            .await
            .unwrap();
        assert!(resolver_saw_job);
        assert!(matches!(result, ProductCreationAcceptOutcome::Conflict));
    }

    #[tokio::test]
    async fn product_creation_accept_replay_and_conflict() {
        let db = Database::open_in_memory().await.unwrap();
        let first = db
            .accept_product_creation("req-1", &intent("/repo/a", "ship it"))
            .await
            .unwrap();
        assert!(matches!(first, ProductCreationAcceptOutcome::Accepted(_)));
        let replay = db
            .accept_product_creation("req-1", &intent("/repo/a", "ship it"))
            .await
            .unwrap();
        assert!(matches!(replay, ProductCreationAcceptOutcome::Replayed(_)));
        let conflict = db
            .accept_product_creation("req-1", &intent("/repo/a", "different"))
            .await
            .unwrap();
        assert!(matches!(conflict, ProductCreationAcceptOutcome::Conflict));
    }

    #[tokio::test]
    async fn product_creation_accept_allocates_server_owned_product_id_and_allows_image_only() {
        let db = Database::open_in_memory().await.unwrap();
        let image_only = ProductCreationIntent {
            access_plan: None,
            origin: ProductCreationOrigin::UserApi,
            cwd: "/repo/img".to_string(),
            objective: "   ".to_string(),
            model: None,
            effort: None,
            images: vec![ProductCreationImage {
                media_type: "image/png".to_string(),
                data: "abc123".to_string(),
            }],
            llm_language: LlmLanguage::Caveman,
            workspace: ProductCreationWorkspace::default(),
        };
        let accepted = match db
            .accept_product_creation("req-img", &image_only)
            .await
            .unwrap()
        {
            ProductCreationAcceptOutcome::Accepted(job) => job,
            other @ (ProductCreationAcceptOutcome::Replayed(_)
            | ProductCreationAcceptOutcome::Conflict) => {
                panic!("expected accepted, got {other:?}")
            }
        };
        assert_eq!(accepted.intent, image_only);
        assert_eq!(accepted.attempt_count, 1);
        assert!(!accepted.product_conversation_id.as_str().is_empty());

        let replay = match db
            .accept_product_creation("req-img", &image_only)
            .await
            .unwrap()
        {
            ProductCreationAcceptOutcome::Replayed(job) => job,
            other @ (ProductCreationAcceptOutcome::Accepted(_)
            | ProductCreationAcceptOutcome::Conflict) => {
                panic!("expected replay, got {other:?}")
            }
        };
        assert_eq!(
            replay.product_conversation_id,
            accepted.product_conversation_id
        );

        let err = db
            .accept_product_creation(
                "req-empty",
                &ProductCreationIntent {
                    access_plan: None,
                    origin: ProductCreationOrigin::UserApi,
                    cwd: "/repo/empty".to_string(),
                    objective: " ".to_string(),
                    model: None,
                    effort: None,
                    images: vec![],
                    llm_language: LlmLanguage::Caveman,
                    workspace: ProductCreationWorkspace::default(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Serialization(_)));
    }

    #[tokio::test]
    async fn product_creation_initial_objective_replay_classification_respects_fingerprint_authority(
    ) {
        let db = Database::open_in_memory().await.unwrap();
        let accepted_intent = intent("/repo/a", "ship it");
        db.accept_product_creation("req-replay", &accepted_intent)
            .await
            .unwrap();
        assert!(db
            .product_creation_objective_already_durably_accepted(
                "req-replay",
                Some(&SteeringAcceptanceFingerprint::Exact(
                    "product-create:req-replay".to_string(),
                )),
                &accepted_intent,
            )
            .await
            .unwrap());
        assert!(!db
            .product_creation_objective_already_durably_accepted(
                "req-replay",
                Some(&SteeringAcceptanceFingerprint::LegacyUnknown),
                &accepted_intent,
            )
            .await
            .unwrap());
        assert!(!db
            .product_creation_objective_already_durably_accepted(
                "req-replay",
                Some(&SteeringAcceptanceFingerprint::Exact(
                    "different-payload".to_string(),
                )),
                &accepted_intent,
            )
            .await
            .unwrap());
        assert!(!db
            .product_creation_objective_already_durably_accepted(
                "req-replay",
                Some(&SteeringAcceptanceFingerprint::Exact(
                    "product-create:req-replay".to_string(),
                )),
                &intent("/repo/a", "different"),
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn product_creation_retry_schedule_is_bounded_to_2_10_30_then_failed() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-retry", &intent("/repo/a", "retry"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let mut claim = db
            .claim_next_product_creation("worker", "token-1", now, chrono::Duration::minutes(5))
            .await
            .unwrap()
            .unwrap();
        for (expected_attempt_count, expected_delay_secs) in [(2, 2_i64), (3, 10), (4, 30)] {
            assert!(db
                .schedule_product_creation_retry(
                    "req-retry",
                    &claim.claim,
                    "temporary failure",
                    now
                )
                .await
                .unwrap());
            let job = db
                .get_product_creation_job("req-retry")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.status, "retry_scheduled");
            assert_eq!(job.attempt_count, expected_attempt_count);
            let retry_at_micros = datetime_to_unix_micros(job.retry_at.unwrap());
            assert_eq!(
                retry_at_micros - datetime_to_unix_micros(now),
                expected_delay_secs * 1_000_000
            );
            claim = db
                .claim_product_creation(
                    "req-retry",
                    "worker",
                    &format!("reclaim-{expected_attempt_count}"),
                    job.retry_at.unwrap(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
        }
        let final_claim = claim;
        assert!(db
            .schedule_product_creation_retry("req-retry", &final_claim.claim, "final failure", now)
            .await
            .unwrap());
        let final_job = db
            .get_product_creation_job("req-retry")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_job.status, "failed");
        assert_eq!(final_job.attempt_count, 4);
        assert!(final_job.retry_at.is_none());
        assert_eq!(final_job.last_error.as_deref(), Some("final failure"));
    }

    #[tokio::test]
    async fn product_creation_retry_uses_attempt_count_not_claim_generation() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-attempts", &intent("/repo/a", "retry"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs SET claim_generation = claim_generation + 5 WHERE request_id = 'req-attempts'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let mut claim = claim;
        claim.claim.generation += 5;
        let current = db
            .get_product_creation_job("req-attempts")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.attempt_count, 1);
        assert!(claim.claim.generation > current.attempt_count);
        assert!(db
            .schedule_product_creation_retry(
                "req-attempts",
                &claim.claim,
                "retry after generation drift",
                now
            )
            .await
            .unwrap());
        let scheduled = db
            .get_product_creation_job("req-attempts")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(scheduled.attempt_count, 2);
        assert_eq!(
            scheduled.retry_at.map(datetime_to_unix_micros),
            Some(datetime_to_unix_micros(now) + 2_000_000)
        );
    }

    #[tokio::test]
    async fn cleanup_ambiguous_requires_a_live_claim() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-cleanup-lease", &intent("/repo/a", "cleanup"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claimed = db
            .claim_product_creation(
                "req-cleanup-lease",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!db
            .mark_product_creation_cleanup_ambiguous(
                "req-cleanup-lease",
                &claimed.claim,
                "cleanup reason",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("req-cleanup-lease")
                .await
                .unwrap()
                .unwrap()
                .status,
            "claimed"
        );

        db.accept_product_creation("req-cleanup-reason", &intent("/repo/a", "cleanup reason"))
            .await
            .unwrap();
        let live_claim = db
            .claim_product_creation(
                "req-cleanup-reason",
                "worker-live",
                "token-live",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .mark_product_creation_cleanup_ambiguous(
                "req-cleanup-reason",
                &live_claim.claim,
                "owner marker does not match durable token",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());
        let ambiguous = db
            .get_product_creation_job("req-cleanup-reason")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ambiguous.status, "cleanup_ambiguous");
        assert_eq!(
            ambiguous.last_error.as_deref(),
            Some("owner marker does not match durable token")
        );
    }

    #[tokio::test]
    async fn product_creation_publication_clears_stale_provisioning_error() {
        let db = Database::open_in_memory().await.unwrap();
        let accepted_intent = intent("/repo/a", "ship it");
        db.accept_product_creation("req-language", &accepted_intent)
            .await
            .unwrap();
        let stored = db
            .get_product_creation_job("req-language")
            .await
            .unwrap()
            .expect("accepted job");
        assert_eq!(stored.intent.llm_language, LlmLanguage::Caveman);

        let now = phoenix_time::utc_now();
        let claimed = db
            .claim_product_creation(
                "req-language",
                "worker-a",
                "token-a",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .expect("claim accepted job");
        assert!(db
            .schedule_product_creation_retry(
                "req-language",
                &claimed.claim,
                "transient provisioning failure",
                now,
            )
            .await
            .unwrap());
        let retried = db
            .get_product_creation_job("req-language")
            .await
            .unwrap()
            .expect("retried job");
        assert_eq!(
            retried.last_error.as_deref(),
            Some("transient provisioning failure")
        );

        let publish_claim = db
            .claim_product_creation(
                "req-language",
                "worker-b",
                "token-b",
                retried.retry_at.expect("retry deadline"),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .expect("claim retry");
        let conversation = published_conversation(
            "conv-language",
            retried.product_conversation_id,
            WorkScopeId::new(),
            "/repo/a",
        );
        advance_to_metadata(&db, "req-language", &publish_claim.claim).await;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-language".to_string(),
                claim: publish_claim.claim,
                conversation,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: "/repo/a".to_string(),
                    worktree_path: "/repo/a".to_string(),
                    branch_name: None,
                    base_branch: None
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    exact_checkout_oid: "repo-id".to_string(),
                    repository_root: "/repo/a".to_string(),
                }),
            })
            .await
            .unwrap());
        let delivery_pending = db
            .get_product_creation_job("req-language")
            .await
            .unwrap()
            .expect("published job");
        assert_eq!(delivery_pending.status, "delivery_pending");
        assert_eq!(delivery_pending.intent.llm_language, LlmLanguage::Caveman);
        assert!(delivery_pending.last_error.is_none());
    }

    #[tokio::test]
    async fn product_creation_claim_can_be_renewed_only_while_live() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-renew", &intent("/repo/a", "renew"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .product_creation_claim_is_live("req-renew", &claim.claim, now)
            .await
            .unwrap());
        assert!(db
            .renew_product_creation_claim(
                "req-renew",
                &claim.claim,
                now + chrono::Duration::seconds(5),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        let job = db
            .get_product_creation_job("req-renew")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            job.claim_lease_until,
            DateTime::<Utc>::from_timestamp_micros(
                (now + chrono::Duration::seconds(35)).timestamp_micros()
            )
        );
        assert!(!db
            .renew_product_creation_claim(
                "req-renew",
                &claim.claim,
                now + chrono::Duration::seconds(36),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap());
        assert!(!db
            .product_creation_claim_is_live(
                "req-renew",
                &claim.claim,
                now + chrono::Duration::seconds(36),
            )
            .await
            .unwrap());
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn product_creation_delivery_retry_is_bounded_and_not_immediately_requeued() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-delivery", &intent("/repo/a", "delivery"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-delivery")
            .await
            .unwrap()
            .unwrap();
        let conv = published_conversation(
            "conv-delivery",
            accepted.product_conversation_id,
            WorkScopeId::new(),
            "/repo/a",
        );
        advance_to_metadata(&db, "req-delivery", &claim.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-delivery".to_string(),
            claim: claim.claim.clone(),
            conversation: conv,
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/a".to_string(),
                worktree_path: "/repo/a".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                exact_checkout_oid: "repo-id".to_string(),
                repository_root: "/repo/a".to_string(),
            }),
        })
        .await
        .unwrap();
        assert!(db
            .claim_next_product_creation_delivery(
                "delivery-worker-early",
                "delivery-token-early",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .is_none());
        let now = phoenix_time::utc_now();
        let mut delivery_claim = claim.claim;
        assert!(db
            .schedule_product_creation_delivery_retry(
                "req-delivery",
                &delivery_claim,
                "delivery failed",
                now,
            )
            .await
            .unwrap());
        let pending = db
            .get_product_creation_job("req-delivery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.delivery_attempt_count, 2);
        assert_eq!(
            pending.delivery_retry_at,
            DateTime::<Utc>::from_timestamp_micros(
                (now + chrono::Duration::seconds(2)).timestamp_micros()
            )
        );
        assert!(db
            .claim_next_product_creation_delivery(
                "delivery-worker-mid",
                "delivery-token-mid",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .is_none());
        for (worker, token, seconds) in [
            ("delivery-worker-2", "delivery-token-2", 3),
            ("delivery-worker-3", "delivery-token-3", 11),
        ] {
            delivery_claim = db
                .claim_next_product_creation_delivery(
                    worker,
                    token,
                    now + chrono::Duration::seconds(seconds),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap()
                .claim;
            assert!(db
                .schedule_product_creation_delivery_retry(
                    "req-delivery",
                    &delivery_claim,
                    "delivery failed",
                    now,
                )
                .await
                .unwrap());
        }
        let fourth = db
            .get_product_creation_job("req-delivery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fourth.delivery_attempt_count, 4);
        assert_eq!(fourth.status, "delivery_pending");
        assert_eq!(
            fourth.delivery_retry_at,
            DateTime::<Utc>::from_timestamp_micros(
                (now + chrono::Duration::seconds(30)).timestamp_micros()
            )
        );
        delivery_claim = db
            .claim_next_product_creation_delivery(
                "delivery-worker-4",
                "delivery-token-4",
                now + chrono::Duration::seconds(31),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap()
            .claim;
        assert!(db
            .schedule_product_creation_delivery_retry(
                "req-delivery",
                &delivery_claim,
                "delivery failed",
                now,
            )
            .await
            .unwrap());
        let exhausted = db
            .get_product_creation_job("req-delivery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exhausted.delivery_attempt_count, 4);
        assert_eq!(exhausted.status, "delivery_failed");
        assert!(exhausted.delivery_retry_at.is_none());
        assert_eq!(exhausted.last_error.as_deref(), Some("delivery failed"));
        assert!(!db
            .schedule_product_creation_delivery_retry(
                "req-delivery",
                &delivery_claim,
                "delivery failed",
                now,
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn persisted_resource_ownership_revalidation_is_fenced_by_live_claim() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-owner-fence", &intent("/repo/a", "owner fence"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-owner-fence",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let resource = "/repo/a/.phoenix/worktrees/owner-fence";
        assert!(db
            .reserve_product_creation_resource(
                "reservation-owner-fence",
                "req-owner-fence",
                &claimed.claim,
                "/repo/a",
                resource,
                now,
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "owner-token",
                now,
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "owner-token",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());

        assert!(db
            .mark_product_creation_resource_present(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "owner-token",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());
        assert!(db
            .record_product_creation_resource_ownership(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "owner-token",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());
        assert!(!db
            .record_product_creation_resource_ownership(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "different-owner-token",
                now + chrono::Duration::seconds(1),
            )
            .await
            .unwrap());

        assert!(db
            .cancel_product_creation("req-owner-fence", now + chrono::Duration::seconds(2))
            .await
            .unwrap());
        assert!(!db
            .record_product_creation_resource_ownership(
                "req-owner-fence",
                &claimed.claim,
                resource,
                "owner-token",
                now + chrono::Duration::seconds(3),
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn product_creation_cancellation_revokes_claim_and_finishes_cancelled() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-cancel", &intent("/repo/a", "cancel"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-cancel",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();

        assert!(db
            .cancel_product_creation("req-cancel", now + chrono::Duration::seconds(1))
            .await
            .unwrap());
        let cancelling = db
            .get_product_creation_job("req-cancel")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelling.status, "cancelling");
        assert_eq!(cancelling.claim_generation, claimed.claim.generation + 1);
        assert!(cancelling.claim_token.is_none());

        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now + chrono::Duration::seconds(1),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, now + chrono::Duration::seconds(2))
            .await
            .unwrap());
        let cancelled = db
            .get_product_creation_job("req-cancel")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert!(cancelled.cancelled_at.is_some());
    }

    #[tokio::test]
    async fn conflicted_cleanup_can_be_released_after_occupant_becomes_absent() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-resolved", &intent("/repo/a", "resolved"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-resolved",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "reservation-resolved",
                "req-resolved",
                &claimed.claim,
                "/repo/a",
                "/repo/a/.phoenix/worktrees/resolved",
                now,
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("req-resolved", now + chrono::Duration::seconds(1))
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now + chrono::Duration::seconds(1),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .mark_product_creation_resource_cleanup_conflict(
                &cleanup,
                "reservation-resolved",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(db
            .release_product_creation_resource(
                &cleanup,
                "reservation-resolved",
                now + chrono::Duration::seconds(3),
            )
            .await
            .unwrap());
        assert!(db
            .finish_product_creation_cleanup(&cleanup, now + chrono::Duration::seconds(3))
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("req-resolved")
                .await
                .unwrap()
                .unwrap()
                .status,
            "cancelled"
        );
    }

    #[tokio::test]
    async fn product_creation_cleanup_conflict_is_durable_and_blocks_finalization() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-conflict", &intent("/repo/a", "conflict"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-conflict",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "reservation-conflict",
                "req-conflict",
                &claimed.claim,
                "/repo/a",
                "/repo/a/.phoenix/worktrees/conflict",
                now,
            )
            .await
            .unwrap());
        assert!(db
            .mark_product_creation_resource_present(
                "req-conflict",
                &claimed.claim,
                "/repo/a/.phoenix/worktrees/conflict",
                "owner-token",
                now,
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("req-conflict", now + chrono::Duration::seconds(1))
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now + chrono::Duration::seconds(1),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cleanup.reservations[0].ownership_token.as_deref(),
            Some("owner-token")
        );
        assert!(db
            .mark_product_creation_resource_cleanup_conflict(
                &cleanup,
                "reservation-conflict",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(db
            .mark_claimed_product_creation_cleanup_ambiguous(
                &cleanup,
                "ownership conflict",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());

        let reservation = db
            .get_product_creation_resource_reservations("req-conflict")
            .await
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(reservation.status, "conflict");
        assert_eq!(reservation.ownership_token.as_deref(), Some("owner-token"));
        let ambiguous = db
            .get_product_creation_job("req-conflict")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ambiguous.status, "cleanup_ambiguous");
        assert_eq!(ambiguous.last_error.as_deref(), Some("ownership conflict"));
        assert!(!db
            .finish_product_creation_cleanup(&cleanup, now + chrono::Duration::seconds(3))
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn persisted_cleanup_conflict_is_idempotent_and_requeued_for_deletion() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-requeue", &intent("/repo/a", "requeue"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-requeue",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "reservation-requeue",
                "req-requeue",
                &claimed.claim,
                "/repo/a",
                "/repo/a/.phoenix/worktrees/requeue",
                now,
            )
            .await
            .unwrap());
        assert!(db
            .cancel_product_creation("req-requeue", now + chrono::Duration::seconds(1))
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now + chrono::Duration::seconds(1),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .mark_product_creation_resource_cleanup_conflict(
                &cleanup,
                "reservation-requeue",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(db
            .mark_product_creation_resource_cleanup_conflict(
                &cleanup,
                "reservation-requeue",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(db
            .mark_claimed_product_creation_cleanup_ambiguous(
                &cleanup,
                "ownership conflict",
                now + chrono::Duration::seconds(2),
            )
            .await
            .unwrap());
        assert!(db
            .request_product_creation_deletion("req-requeue", now + chrono::Duration::seconds(3),)
            .await
            .unwrap());
        let deletion = db
            .claim_next_product_creation_cleanup(
                "deletion-worker",
                "deletion-token",
                now + chrono::Duration::seconds(3),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .release_product_creation_resource(
                &deletion,
                "reservation-requeue",
                now + chrono::Duration::seconds(4),
            )
            .await
            .unwrap());
        assert!(db
            .finish_product_creation_cleanup(&deletion, now + chrono::Duration::seconds(4))
            .await
            .unwrap());
        assert!(db
            .get_product_creation_job("req-requeue")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn product_creation_deletion_tombstone_is_physically_removed_after_cleanup() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-delete", &intent("/repo/a", "delete"))
            .await
            .unwrap();

        assert!(db
            .request_product_creation_deletion("req-delete", now)
            .await
            .unwrap());
        let tombstone = db
            .get_product_creation_job("req-delete")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tombstone.status, "deletion_pending");
        assert!(tombstone.deletion_requested_at.is_some());

        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, now + chrono::Duration::seconds(1))
            .await
            .unwrap());
        assert!(db
            .get_product_creation_job("req-delete")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn delivery_claim_is_exclusive_across_two_database_handles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("product-delivery-claim.sqlite");
        let path = path.to_string_lossy().to_string();
        let db1 = Database::open_migrated_for_test(&path).await.unwrap();
        let db2 = Database::open(&path).await.unwrap();
        crate::migrations::run_pending_migrations(db2.pool())
            .await
            .unwrap();

        db1.accept_product_creation("req-delivery-claim", &intent("/repo/a", "delivery"))
            .await
            .unwrap();
        let claim = db1
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db1
            .get_product_creation_job("req-delivery-claim")
            .await
            .unwrap()
            .unwrap();
        let conv = published_conversation(
            "conv-delivery-claim",
            accepted.product_conversation_id,
            WorkScopeId::new(),
            "/repo/a",
        );
        let delivery_claim_at = claim.claim.lease_until + chrono::Duration::seconds(1);
        advance_to_metadata(&db1, "req-delivery-claim", &claim.claim).await;
        db1.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-delivery-claim".to_string(),
            claim: claim.claim,
            conversation: conv,
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/a".to_string(),
                worktree_path: "/repo/a".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                exact_checkout_oid: "repo-id".to_string(),
                repository_root: "/repo/a".to_string(),
            }),
        })
        .await
        .unwrap();

        let now = delivery_claim_at;
        let first = db1
            .claim_next_product_creation_delivery(
                "delivery-worker-a",
                "delivery-token-a",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap();
        let second = db2
            .claim_next_product_creation_delivery(
                "delivery-worker-b",
                "delivery-token-b",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap();
        assert!(first.is_some());
        assert!(second.is_none());
    }

    #[tokio::test]
    async fn delivery_completion_requires_current_claim_and_exact_acceptance() {
        assert_delivery_completion_admission(false).await;
    }

    #[tokio::test]
    async fn delivery_completion_preserves_archived_history() {
        assert_delivery_completion_admission(true).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn assert_delivery_completion_admission(closed: bool) {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-delivery-complete", &intent("/repo/a", "delivery"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-delivery-complete")
            .await
            .unwrap()
            .unwrap();
        let mut conv = published_conversation(
            "conv-delivery-complete",
            accepted.product_conversation_id.clone(),
            WorkScopeId::new(),
            "/repo/a",
        );
        conv.archived = true;

        advance_to_metadata(&db, "req-delivery-complete", &claim.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-delivery-complete".to_string(),
            claim: claim.claim.clone(),
            conversation: conv,
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/a".to_string(),
                worktree_path: "/repo/a".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                exact_checkout_oid: "repo-id".to_string(),
                repository_root: "/repo/a".to_string(),
            }),
        })
        .await
        .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs
             SET status = 'delivery_failed', delivery_retry_at_unix_micros = NULL,
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL
             WHERE request_id = 'req-delivery-complete'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let retryable_lifecycle: String = sqlx::query_scalar(
            "SELECT ordinary_lifecycle FROM product_conversations WHERE id = ?1",
        )
        .bind(accepted.product_conversation_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(retryable_lifecycle, "open");
        assert!(db
            .retry_failed_product_creation_delivery("req-delivery-complete")
            .await
            .unwrap());
        let delivery = db
            .claim_next_product_creation_delivery(
                "delivery-worker",
                "delivery-token",
                claim.claim.lease_until + chrono::Duration::seconds(1),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!db
            .complete_product_creation_delivery(
                "req-delivery-complete",
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact("wrong-fingerprint".to_string()),
                &delivery.job.intent.live_intent().unwrap(),
            )
            .await
            .unwrap());
        db.append_product_creation_steering_entry(
            &delivery,
            &phoenix_core::domain::sm_event::SteerEntry {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: delivery.job.intent.objective.clone(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                message_id: "req-delivery-complete".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
            "product-create:req-delivery-complete",
        )
        .await
        .unwrap();
        let stale_claim = ProductCreationClaim {
            worker_id: delivery.claim.worker_id.clone(),
            token: "stale-token".to_string(),
            generation: delivery.claim.generation,
            lease_until: delivery.claim.lease_until,
        };
        assert!(!db
            .complete_product_creation_delivery(
                "req-delivery-complete",
                &stale_claim,
                &SteeringAcceptanceFingerprint::Exact(
                    "product-create:req-delivery-complete".to_string(),
                ),
                &delivery.job.intent.live_intent().unwrap(),
            )
            .await
            .unwrap());
        if closed {
            let (archived, lifecycle) = (true, "history");
            sqlx::query("UPDATE product_conversations SET ordinary_lifecycle = ?2 WHERE id = ?1")
                .bind(accepted.product_conversation_id.as_str())
                .bind(lifecycle)
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query(
                "UPDATE conversations SET archived = ?1 WHERE id = 'conv-delivery-complete'",
            )
            .bind(archived)
            .execute(db.pool())
            .await
            .unwrap();
            assert!(!db
                .complete_product_creation_delivery(
                    "req-delivery-complete",
                    &delivery.claim,
                    &SteeringAcceptanceFingerprint::Exact(
                        "product-create:req-delivery-complete".to_string(),
                    ),
                    &delivery.job.intent.live_intent().unwrap(),
                )
                .await
                .unwrap());
            assert_eq!(
                db.get_conversation("conv-delivery-complete")
                    .await
                    .unwrap()
                    .archived,
                archived
            );
            let actual_lifecycle: String = sqlx::query_scalar(
                "SELECT ordinary_lifecycle FROM product_conversations WHERE id = ?1",
            )
            .bind(accepted.product_conversation_id.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(actual_lifecycle, lifecycle);
            let job = db
                .get_product_creation_job("req-delivery-complete")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.status, "delivery_pending");
            assert_eq!(job, delivery.job);
            return;
        }

        let before_completion = db
            .get_product_creation_job("req-delivery-complete")
            .await
            .unwrap()
            .unwrap();
        for (stage, timestamp) in [
            (
                "commit_metadata",
                before_completion.stage_updated_at.timestamp_micros(),
            ),
            (
                "bootstrap_initial_turn",
                (phoenix_time::utc_now() + chrono::Duration::minutes(1)).timestamp_micros(),
            ),
        ] {
            sqlx::query(
                "UPDATE product_creation_jobs SET provisioning_stage = ?1,
                     stage_updated_at_unix_micros = ?2 WHERE request_id = 'req-delivery-complete'",
            )
            .bind(stage)
            .bind(timestamp)
            .execute(db.pool())
            .await
            .unwrap();
            let before = db
                .get_product_creation_job("req-delivery-complete")
                .await
                .unwrap()
                .unwrap();
            assert!(!db
                .complete_product_creation_delivery(
                    "req-delivery-complete",
                    &delivery.claim,
                    &SteeringAcceptanceFingerprint::Exact(
                        "product-create:req-delivery-complete".to_string()
                    ),
                    &delivery.job.intent.live_intent().unwrap(),
                )
                .await
                .unwrap());
            assert_eq!(
                db.get_product_creation_job("req-delivery-complete")
                    .await
                    .unwrap()
                    .unwrap(),
                before
            );
            assert!(
                db.get_conversation("conv-delivery-complete")
                    .await
                    .unwrap()
                    .archived
            );
        }
        sqlx::query(
            "UPDATE product_creation_jobs SET provisioning_stage = 'bootstrap_initial_turn',
                 stage_updated_at_unix_micros = ?1 WHERE request_id = 'req-delivery-complete'",
        )
        .bind(before_completion.stage_updated_at.timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();

        assert!(db
            .complete_product_creation_delivery(
                "req-delivery-complete",
                &delivery.claim,
                &SteeringAcceptanceFingerprint::Exact(
                    "product-create:req-delivery-complete".to_string(),
                ),
                &delivery.job.intent.live_intent().unwrap(),
            )
            .await
            .unwrap());
        assert!(
            !db.get_conversation("conv-delivery-complete")
                .await
                .unwrap()
                .archived
        );
        let lifecycle: String = sqlx::query_scalar(
            "SELECT ordinary_lifecycle FROM product_conversations WHERE id = ?1",
        )
        .bind(delivery.job.product_conversation_id.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(lifecycle, "open");
        let completed = db
            .get_product_creation_job("req-delivery-complete")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, "published");
        assert!(completed.claim_worker_id.is_none());
        assert!(completed.claim_token.is_none());
        assert!(completed.claim_lease_until.is_none());
        assert!(completed.delivery_retry_at.is_none());
        assert_eq!(
            completed.provisioning_stage,
            ProductCreationProvisioningStage::FinalizePublication
        );
        assert!(completed.stage_updated_at >= before_completion.stage_updated_at);
    }

    #[tokio::test]
    async fn published_product_creation_rejects_cancel_and_pending_delete() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        db.accept_product_creation("req-published-lifecycle", &intent("/repo/a", "published"))
            .await
            .unwrap();
        let claimed = db
            .claim_product_creation(
                "req-published-lifecycle",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "req-published-lifecycle", &claimed.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-published-lifecycle".to_string(),
            claim: claimed.claim.clone(),
            conversation: published_conversation(
                "conv-published-lifecycle",
                claimed.job.product_conversation_id.clone(),
                WorkScopeId::new(),
                "/repo/a",
            ),
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/a".to_string(),
                worktree_path: "/repo/a".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                repository_root: "/repo/a".to_string(),
                exact_checkout_oid: "abc123".to_string(),
            }),
        })
        .await
        .unwrap();

        let delivery = ClaimedProductCreationJob {
            claim: claimed.claim,
            job: db
                .get_product_creation_job("req-published-lifecycle")
                .await
                .unwrap()
                .unwrap(),
        };
        db.append_product_creation_steering_entry(
            &delivery,
            &delivery_entry(&delivery),
            "product-create:req-published-lifecycle",
        )
        .await
        .unwrap();

        assert!(!db
            .cancel_product_creation("req-published-lifecycle", now)
            .await
            .unwrap());
        assert!(!db
            .request_product_creation_deletion("req-published-lifecycle", now)
            .await
            .unwrap());
        assert!(!db
            .retry_failed_product_creation_delivery("req-published-lifecycle")
            .await
            .unwrap());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn generic_lifecycle_mutations_exclude_federated_jobs() {
        use crate::federation_conversation_authority::enroll_test_peer;
        use phoenix_core::domain::db_schema::SourceToolCall;

        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();
        let caller = InstanceId::new();
        let authority = enroll_test_peer(&db, caller, b"lifecycle-peer").await;

        let federated_intent = |suffix: &str| {
            let mut value = intent("/repo/federated", "federated lifecycle");
            value.origin = ProductCreationOrigin::FederatedConversation {
                source_instance_id: caller,
                product_conversation_id: ProductConversationId::new(),
                transcript_id: format!("source-transcript-{suffix}"),
                source_call: SourceToolCall {
                    message_id: format!("source-message-{suffix}"),
                    tool_use_id: format!("source-tool-{suffix}"),
                },
            };
            value
        };
        for (request_id, suffix) in [
            ("federated-cancel", "cancel"),
            ("federated-delete", "delete"),
            ("federated-delivery", "delivery"),
        ] {
            let value = federated_intent(suffix);
            db.accept_product_creation_as_federation(&authority, request_id, |_| Ok(value.clone()))
                .await
                .established()
                .expect("creation outcome classified")
                .unwrap();
        }

        assert!(!db
            .cancel_product_creation("federated-cancel", now)
            .await
            .unwrap());
        assert!(!db
            .request_product_creation_deletion("federated-delete", now)
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("federated-cancel")
                .await
                .unwrap()
                .unwrap()
                .status,
            "accepted"
        );
        assert_eq!(
            db.get_product_creation_job("federated-delete")
                .await
                .unwrap()
                .unwrap()
                .status,
            "accepted"
        );

        let claimed = db
            .claim_product_creation(
                "federated-delivery",
                "worker",
                "token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "federated-delivery", &claimed.claim).await;
        let published = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "federated-delivery".into(),
                claim: claimed.claim,
                conversation: published_conversation(
                    "conv-federated-delivery",
                    claimed.job.product_conversation_id,
                    WorkScopeId::new(),
                    "/repo/federated",
                ),
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: "/repo/federated".into(),
                    worktree_path: "/repo/federated".into(),
                    branch_name: None,
                    base_branch: None,
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    repository_root: "/repo/federated".into(),
                    exact_checkout_oid: "abc123".into(),
                }),
            })
            .await
            .unwrap();
        assert!(published);
        sqlx::query(
            "UPDATE product_creation_jobs
             SET status = 'delivery_failed', delivery_retry_at_unix_micros = NULL,
                 claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL
             WHERE request_id = 'federated-delivery'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        assert!(!db
            .product_creation_delivery_retryable("federated-delivery")
            .await
            .unwrap());
        assert!(!db
            .retry_failed_product_creation_delivery("federated-delivery")
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_job("federated-delivery")
                .await
                .unwrap()
                .unwrap()
                .status,
            "delivery_failed"
        );

        db.accept_product_creation("ordinary-cancel", &intent("/repo/a", "ordinary"))
            .await
            .unwrap();
        assert!(db
            .cancel_product_creation("ordinary-cancel", now)
            .await
            .unwrap());
        db.accept_product_creation("ordinary-delete", &intent("/repo/a", "ordinary"))
            .await
            .unwrap();
        assert!(db
            .request_product_creation_deletion("ordinary-delete", now)
            .await
            .unwrap());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn recovery_discovery_excludes_federated_jobs_in_every_recovery_status() {
        use crate::federation_conversation_authority::enroll_test_peer;
        use phoenix_core::domain::db_schema::SourceToolCall;

        let db = Database::open_in_memory().await.unwrap();
        let caller = InstanceId::new();
        let authority = enroll_test_peer(&db, caller, b"recovery-peer").await;
        let statuses = [
            "accepted",
            "claimed",
            "retry_scheduled",
            "cancelling",
            "failed",
            "cancelled",
            "delivery_failed",
            "delivery_pending",
            "cleanup_ambiguous",
        ];
        for status in statuses {
            let local_request = format!("local-{status}");
            let remote_request = format!("federated-{status}");
            db.accept_product_creation(&local_request, &intent("/repo/recovery", status))
                .await
                .unwrap();
            let mut remote_intent = intent("/repo/recovery", status);
            remote_intent.origin = ProductCreationOrigin::FederatedConversation {
                source_instance_id: caller,
                product_conversation_id: ProductConversationId::new(),
                transcript_id: format!("source-transcript-{status}"),
                source_call: SourceToolCall {
                    message_id: format!("source-message-{status}"),
                    tool_use_id: format!("source-tool-{status}"),
                },
            };
            db.accept_product_creation_as_federation(&authority, &remote_request, |_| {
                Ok(remote_intent.clone())
            })
            .await
            .established()
            .expect("creation outcome classified")
            .unwrap();

            for request_id in [&local_request, &remote_request] {
                if matches!(status, "delivery_pending" | "delivery_failed") {
                    let claimed = db
                        .claim_product_creation(
                            request_id,
                            "worker",
                            "token",
                            phoenix_time::utc_now(),
                            chrono::Duration::minutes(5),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                    advance_to_metadata(&db, request_id, &claimed.claim).await;
                    assert!(db
                        .publish_product_creation_atomically(&ProductCreationPublishInput {
                            request_id: request_id.clone(),
                            claim: claimed.claim,
                            conversation: published_conversation(
                                &format!("conv-{request_id}"),
                                claimed.job.product_conversation_id,
                                WorkScopeId::new(),
                                "/repo/recovery",
                            ),
                            authority_kind: AuthorityKind::Work,
                            environment: EnvironmentContext::AllocatedWorktree {
                                cwd: "/repo/recovery".into(),
                                worktree_path: "/repo/recovery".into(),
                                branch_name: None,
                                base_branch: None
                            },
                            git_publication: Some(ProductCreationGitPublicationFacts {
                                repository_root: "/repo/recovery".into(),
                                exact_checkout_oid: "abc123".into(),
                            }),
                        })
                        .await
                        .unwrap());
                }
                sqlx::query(
                    "UPDATE product_creation_jobs
                     SET status = ?2,
                         claim_worker_id = CASE WHEN ?2 = 'claimed' THEN 'worker' END,
                         claim_token = CASE WHEN ?2 = 'claimed' THEN 'token' END,
                         claim_lease_until_unix_micros = CASE WHEN ?2 = 'claimed' THEN ?3 END,
                         retry_at_unix_micros = CASE WHEN ?2 = 'retry_scheduled' THEN ?3 END,
                         cancelled_at_unix_micros = CASE WHEN ?2 = 'cancelled' THEN ?3 END,
                         delivery_retry_at_unix_micros = NULL
                     WHERE request_id = ?1",
                )
                .bind(request_id)
                .bind(status)
                .bind(phoenix_time::utc_now().timestamp_micros())
                .execute(&db.pool)
                .await
                .unwrap();
            }
        }

        let rows = db.list_product_creation_recovery_jobs(None).await.unwrap();
        assert_eq!(rows.len(), statuses.len());
        for status in statuses {
            let row = rows
                .iter()
                .find(|row| row.request_id == format!("local-{status}"))
                .unwrap_or_else(|| panic!("local {status} job must remain discoverable"));
            assert_eq!(row.status, status);
            assert_eq!(row.intent.origin, ProductCreationOrigin::UserApi);
        }
        assert!(!rows.iter().any(|row| matches!(
            row.intent.origin,
            ProductCreationOrigin::FederatedConversation { .. }
        )));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn list_product_creation_recovery_jobs_filters_and_orders_user_visible_rows() {
        let db = Database::open_in_memory().await.unwrap();
        let now = phoenix_time::utc_now();

        db.accept_product_creation("req-accepted", &intent("/repo/accepted", "accepted"))
            .await
            .unwrap();
        db.accept_product_creation("req-claimed", &intent("/repo/claimed", "claimed"))
            .await
            .unwrap();
        db.claim_product_creation(
            "req-claimed",
            "worker",
            "token",
            now,
            chrono::Duration::seconds(30),
        )
        .await
        .unwrap();
        db.accept_product_creation("req-retry", &intent("/repo/retry", "retry"))
            .await
            .unwrap();
        let retry_claim = db
            .claim_product_creation(
                "req-retry",
                "worker-retry",
                "token-retry",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .schedule_product_creation_retry("req-retry", &retry_claim.claim, "boom", now)
            .await
            .unwrap());

        db.accept_product_creation("req-failed", &intent("/repo/failed", "failed"))
            .await
            .unwrap();
        let failed_claim = db
            .claim_product_creation(
                "req-failed",
                "worker-failed",
                "token-failed",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE product_creation_jobs SET attempt_count = ?2 WHERE request_id = ?1")
            .bind("req-failed")
            .bind(PRODUCT_CREATION_MAX_ATTEMPTS)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(db
            .schedule_product_creation_retry("req-failed", &failed_claim.claim, "failed badly", now)
            .await
            .unwrap());

        db.accept_product_creation("req-cancelled", &intent("/repo/cancelled", "cancelled"))
            .await
            .unwrap();
        assert!(db
            .cancel_product_creation("req-cancelled", now)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "cleanup-worker",
                "cleanup-token",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .finish_product_creation_cleanup(&cleanup, now)
            .await
            .unwrap());

        db.accept_product_creation("req-delivery", &intent("/repo/delivery", "delivery"))
            .await
            .unwrap();
        let delivery_claim = db
            .claim_product_creation(
                "req-delivery",
                "worker-delivery",
                "token-delivery",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-delivery")
            .await
            .unwrap()
            .unwrap();
        let expected_published_product_id = accepted.product_conversation_id.to_string();
        advance_to_metadata(&db, "req-delivery", &delivery_claim.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-delivery".to_string(),
            claim: delivery_claim.claim.clone(),
            conversation: published_conversation(
                "conv-delivery",
                accepted.product_conversation_id,
                WorkScopeId::new(),
                "/repo/delivery",
            ),
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/delivery".to_string(),
                worktree_path: "/repo/delivery".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                repository_root: "/repo/delivery".to_string(),
                exact_checkout_oid: "abc123".to_string(),
            }),
        })
        .await
        .unwrap();
        let delivery_claim = db
            .claim_next_product_creation_delivery(
                "delivery-worker",
                "delivery-token",
                delivery_claim.claim.lease_until + chrono::Duration::seconds(1),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let mut active_delivery_claim = delivery_claim.claim;
        for i in 1..=4 {
            assert!(db
                .schedule_product_creation_delivery_retry(
                    "req-delivery",
                    &active_delivery_claim,
                    &format!("delivery failure {i}"),
                    now + chrono::Duration::seconds(i),
                )
                .await
                .unwrap());
            if i < 4 {
                active_delivery_claim = db
                    .claim_next_product_creation_delivery(
                        &format!("delivery-worker-{i}"),
                        &format!("delivery-token-{i}"),
                        now + chrono::Duration::seconds(i + 40),
                        chrono::Duration::minutes(5),
                    )
                    .await
                    .unwrap()
                    .unwrap()
                    .claim;
            }
        }

        db.accept_product_creation("req-published", &intent("/repo/published", "published"))
            .await
            .unwrap();
        let published_claim = db
            .claim_product_creation(
                "req-published",
                "worker-published",
                "token-published",
                now,
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "req-published", &published_claim.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-published".to_string(),
            claim: published_claim.claim,
            conversation: published_conversation(
                "conv-published",
                db.get_product_creation_job("req-published")
                    .await
                    .unwrap()
                    .unwrap()
                    .product_conversation_id,
                WorkScopeId::new(),
                "/repo/published",
            ),
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/published".to_string(),
                worktree_path: "/repo/published".to_string(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                repository_root: "/repo/published".to_string(),
                exact_checkout_oid: "def456".to_string(),
            }),
        })
        .await
        .unwrap();

        db.accept_product_creation("req-delete-hidden", &intent("/repo/delete", "delete"))
            .await
            .unwrap();
        assert!(db
            .request_product_creation_deletion("req-delete-hidden", now)
            .await
            .unwrap());

        let rows = db.list_product_creation_recovery_jobs(None).await.unwrap();
        let statuses: std::collections::HashMap<_, _> = rows
            .iter()
            .map(|row| (row.request_id.as_str(), row.status.as_str()))
            .collect();
        assert_eq!(statuses.len(), 7);
        assert_eq!(statuses.get("req-delivery"), Some(&"delivery_failed"));
        assert_eq!(statuses.get("req-published"), Some(&"delivery_pending"));
        assert_eq!(statuses.get("req-cancelled"), Some(&"cancelled"));
        assert_eq!(statuses.get("req-failed"), Some(&"failed"));
        assert_eq!(statuses.get("req-retry"), Some(&"retry_scheduled"));
        assert_eq!(statuses.get("req-claimed"), Some(&"claimed"));
        assert_eq!(statuses.get("req-accepted"), Some(&"accepted"));
        let failed = rows
            .iter()
            .find(|row| row.request_id == "req-failed")
            .unwrap();
        assert_eq!(failed.last_error.as_deref(), Some("failed badly"));
        let delivery = rows
            .iter()
            .find(|row| row.request_id == "req-delivery")
            .unwrap();
        assert_eq!(delivery.intent.cwd, "/repo/delivery");
        assert_eq!(delivery.intent.objective, "delivery");
        assert_eq!(delivery.last_error.as_deref(), Some("delivery failure 4"));
        assert_eq!(
            delivery.published_product_conversation_id.as_deref(),
            Some(expected_published_product_id.as_str())
        );
        let accepted = rows
            .iter()
            .find(|row| row.request_id == "req-accepted")
            .unwrap();
        assert_eq!(accepted.published_product_conversation_id, None);
        assert!(rows.iter().all(|row| row.request_id != "req-delete-hidden"));
    }

    #[tokio::test]
    async fn worktree_identity_migration_upgrades_source_identity_schema() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("candidate.db");
        let path = path.to_str().unwrap();
        let db = Database::open_prefix_for_test(path, 227).await.unwrap();
        sqlx::query("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros) VALUES ('candidate', 'candidate-product', '/repo/a', 'preserve', 'phoenix-native', 'accepted', 0, 0)")
            .execute(db.pool()).await.unwrap();
        db.pool().close().await;
        drop(db);

        let db = Database::open(path).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        let applied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = 228 AND name = 'product_creation_worktree_identity')",
        ).fetch_one(db.pool()).await.unwrap();
        assert!(applied);
        assert!(db
            .get_product_creation_job("candidate")
            .await
            .unwrap()
            .is_some());
        let table: (i64,) =
            sqlx::query_as("SELECT count(*) FROM product_creation_worktree_identities")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(table.0, 0);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn migration_227_preserves_interrupted_pin_and_published_conversation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.db");
        let path = path.to_str().unwrap();
        let db = Database::open_prefix_for_test(path, 226).await.unwrap();
        let product_id = "legacy-published-product";
        let conversation_id = "legacy-published-conversation";
        sqlx::raw_sql(
            "INSERT INTO work_scopes (id, authority_kind, environment_kind, cwd, created_at, updated_at)
                 VALUES ('legacy-scope', 'work', 'unowned_cwd', '/repo/a', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
             INSERT INTO product_conversations (id, kind, ordinary_lifecycle)
                 VALUES ('legacy-published-product', 'ordinary', 'open');
             INSERT INTO conversations (id, product_conversation_id, work_scope_id, runtime_role, user_initiated, state_updated_at, created_at, updated_at)
                 VALUES ('legacy-published-conversation', 'legacy-published-product', 'legacy-scope', 'user', 1, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z');
             INSERT INTO product_creation_jobs (
                 request_id, product_conversation_id, cwd, objective, llm_language,
                 status, published_product_id, published_conversation_id,
                 accepted_at_unix_micros, updated_at_unix_micros, claim_generation
             ) VALUES (
                 'legacy-published', 'legacy-published-product', '/repo/a',
                 'inspect repository', 'phoenix-native', 'published',
                 'legacy-published-product', 'legacy-published-conversation', 0, 0, 1
             );",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let published: (String, String) = sqlx::query_as("SELECT published_product_id, published_conversation_id FROM product_creation_jobs WHERE request_id = 'legacy-published'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            published,
            (product_id.into(), "legacy-published-conversation".into())
        );

        sqlx::raw_sql("INSERT INTO product_creation_jobs (request_id, product_conversation_id, cwd, objective, llm_language, status, accepted_at_unix_micros, updated_at_unix_micros, claim_generation, claim_worker_id, claim_token, claim_lease_until_unix_micros, pin_exact_checkout_oid, pin_logical_base, pin_freshness) VALUES ('legacy-interrupted', 'legacy-interrupted-product', '/repo/old', 'interrupted', 'phoenix-native', 'claimed', 0, 0, 1, 'worker', 'token', 9999999999999999, 'abc123', 'main', 'fresh');
            INSERT INTO product_creation_resource_reservations (id, request_id, generation, repository_identity, resource_identity, status, created_at_unix_micros, updated_at_unix_micros) VALUES ('legacy-reservation', 'legacy-interrupted', 1, '/repo/old', '/worktree/old', 'reserved', 0, 0);")
            .execute(db.pool()).await.unwrap();
        db.pool().close().await;
        drop(db);

        let db = Database::open(path).await.unwrap();
        crate::migrations::run_pending_migrations(db.pool())
            .await
            .unwrap();
        let applied: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = 227 AND name = 'product_creation_source_identity')",
        ).fetch_one(db.pool()).await.unwrap();
        assert!(applied);
        let job = db
            .get_product_creation_job("legacy-interrupted")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.pin_exact_checkout_oid.as_deref(), Some("abc123"));
        assert_eq!(job.pin_logical_base.as_deref(), Some("main"));
        assert!(db
            .product_creation_source_identity("legacy-interrupted")
            .await
            .unwrap()
            .is_none());
        let reservations = db
            .get_product_creation_resource_reservations("legacy-interrupted")
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert_eq!(reservations[0].resource_identity, "/worktree/old");
        assert_ne!(reservations[0].status, "released");
        let published = db
            .get_product_creation_job("legacy-published")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            published.published_product_id.as_ref().unwrap().as_str(),
            product_id
        );
        assert_eq!(
            published.published_conversation_id.as_deref(),
            Some(conversation_id)
        );
        assert!(db
            .resolve_ordinary_product_conversation(product_id)
            .await
            .is_ok());
        assert!(db
            .read_ordinary_product_conversation_snapshot(product_id, None, 10)
            .await
            .is_ok());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn product_creation_source_pin_is_atomic_and_claim_fenced() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("source-pin", &intent("/repo/a", "pin"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        let identity = crate::project_root_observation::CheckoutIdentity {
            checkout: "1:2".into(),
            git_dir: "1:3".into(),
            common_dir: "1:4".into(),
        };
        let mut stale = claim.claim.clone();
        stale.token = "wrong".into();
        assert!(!db
            .pin_product_creation_with_source(
                "source-pin",
                &stale,
                "oid",
                "main",
                "/repo/a",
                &identity
            )
            .await
            .unwrap());
        assert!(db
            .product_creation_source_identity("source-pin")
            .await
            .unwrap()
            .is_none());
        assert!(db
            .get_product_creation_job("source-pin")
            .await
            .unwrap()
            .unwrap()
            .pin_exact_checkout_oid
            .is_none());
        assert!(db
            .pin_product_creation_with_source(
                "source-pin",
                &claim.claim,
                "oid",
                "main",
                "/repo/a",
                &identity
            )
            .await
            .unwrap());
        assert!(!db
            .pin_product_creation_with_source(
                "source-pin",
                &claim.claim,
                "other",
                "main",
                "/repo/a",
                &identity
            )
            .await
            .unwrap());
        assert_eq!(
            db.product_creation_source_identity("source-pin")
                .await
                .unwrap(),
            Some(("/repo/a".into(), identity))
        );
        assert_eq!(
            db.get_product_creation_job("source-pin")
                .await
                .unwrap()
                .unwrap()
                .pin_exact_checkout_oid
                .as_deref(),
            Some("oid")
        );
    }

    #[tokio::test]
    async fn product_creation_pin_once() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-2", &intent("/repo/a", "pin"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::seconds(30),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            db.pin_product_creation_once("req-2", &claim.claim, "oid", "main", "fresh")
                .await
                .unwrap(),
            ProductCreationPinOutcome::Pinned(_)
        ));
        assert!(matches!(
            db.pin_product_creation_once("req-2", &claim.claim, "oid", "main", "fresh")
                .await
                .unwrap(),
            ProductCreationPinOutcome::Same(_)
        ));
        assert!(matches!(
            db.pin_product_creation_once("req-2", &claim.claim, "other", "main", "fresh")
                .await
                .unwrap(),
            ProductCreationPinOutcome::Conflict(_)
        ));
    }

    #[tokio::test]
    async fn product_creation_pin_requires_live_claim() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-pin-live", &intent("/repo/a", "pin"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs SET claim_lease_until_unix_micros = ?2 WHERE request_id = ?1",
        )
        .bind("req-pin-live")
        .bind(now.timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        let expired = ProductCreationClaim {
            lease_until: now,
            ..claim.claim.clone()
        };
        assert!(matches!(
            db.pin_product_creation_once("req-pin-live", &expired, "oid", "main", "fresh")
                .await
                .unwrap(),
            ProductCreationPinOutcome::Conflict(_)
        ));
    }

    #[tokio::test]
    async fn product_creation_publish_rollback_no_publication() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-3", &intent("/repo/a", "rollback"))
            .await
            .unwrap();
        let claimed = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db.get_product_creation_job("req-3").await.unwrap().unwrap();
        let scope = WorkScopeId::new();
        let conv = published_conversation(
            "conv-dup",
            accepted.product_conversation_id,
            scope,
            "/repo/a",
        );
        db.create_conversation("conv-dup", "conv-dup", "/repo/original", true, None, None)
            .await
            .unwrap();
        advance_to_metadata(&db, "req-3", &claimed.claim).await;
        let outcome = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-3".to_string(),
                claim: claimed.claim,
                conversation: conv.clone(),
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/a".to_string(),
                },
                git_publication: None,
            })
            .await;
        assert!(outcome.is_err());
        assert!(db
            .get_product_creation_job("req-3")
            .await
            .unwrap()
            .unwrap()
            .published_conversation_id
            .is_none());
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM product_conversation_work_scopes WHERE product_conversation_id = ?1")
            .bind(conv.product_conversation_id.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(exists, 0);
    }

    #[tokio::test]
    async fn product_creation_publication_requires_live_claim() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-live-publish", &intent("/repo/a", "publish"))
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        let claim = db
            .claim_next_product_creation("worker", "token", now, chrono::Duration::seconds(30))
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-live-publish")
            .await
            .unwrap()
            .unwrap();
        let conv = published_conversation(
            "conv-live-publish",
            accepted.product_conversation_id,
            WorkScopeId::new(),
            "/repo/a",
        );
        advance_to_metadata(&db, "req-live-publish", &claim.claim).await;
        sqlx::query(
            "UPDATE product_creation_jobs SET claim_lease_until_unix_micros = ?2 WHERE request_id = ?1",
        )
        .bind("req-live-publish")
        .bind(now.timestamp_micros())
        .execute(db.pool())
        .await
        .unwrap();
        let expired_claim = ProductCreationClaim {
            lease_until: now,
            ..claim.claim
        };
        let ok = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-live-publish".to_string(),
                claim: expired_claim,
                conversation: conv,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/a".to_string(),
                },
                git_publication: None,
            })
            .await
            .unwrap();
        assert!(!ok);
    }

    #[tokio::test]
    async fn product_creation_publish_records_atomic_owner() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-4", &intent("/repo/a", "owner"))
            .await
            .unwrap();
        let claimed = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db.get_product_creation_job("req-4").await.unwrap().unwrap();
        let product_id = accepted.product_conversation_id.clone();
        let scope = WorkScopeId::new();
        let conv =
            published_conversation("conv-owner", product_id.clone(), scope.clone(), "/repo/a");
        advance_to_metadata(&db, "req-4", &claimed.claim).await;
        let ok = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-4".to_string(),
                claim: claimed.claim,
                conversation: conv,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/a".to_string(),
                },
                git_publication: None,
            })
            .await
            .unwrap();
        assert!(ok);
        let owner: (String, String) = sqlx::query_as("SELECT product_conversation_id, work_scope_id FROM product_conversation_work_scopes WHERE product_conversation_id = ?1")
            .bind(product_id.as_str())
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(owner.0, product_id.as_str());
        assert_eq!(owner.1, scope.as_str());
        assert_eq!(
            db.auto_continue_on_context_exhaustion(&product_id)
                .await
                .unwrap(),
            crate::AutoContinueOnContextExhaustion::Enabled
        );
        assert!(db
            .automatic_continuation_admission("conv-owner")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "Checks foundation lifecycle and retained creation receipt through publication and deletion"
    )]
    async fn git_product_creation_publish_keeps_repository_foundation_dormant() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-cascade", &intent("/repo/hidden", "owner"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker",
                "token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-cascade")
            .await
            .unwrap()
            .unwrap();
        let scope = WorkScopeId::new();
        let product_id = accepted.product_conversation_id.clone();
        let conv = published_conversation(
            "conv-cascade",
            product_id.clone(),
            scope.clone(),
            "/repo/hidden",
        );
        advance_to_metadata(&db, "req-cascade", &claim.claim).await;
        assert!(db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-cascade".to_string(),
                claim: claim.claim,
                conversation: conv,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: "/repo/hidden/.phoenix/worktrees/conv-cascade".to_string(),
                    worktree_path: "/repo/hidden/.phoenix/worktrees/conv-cascade".to_string(),
                    branch_name: None,
                    base_branch: Some("main".to_string()),
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    exact_checkout_oid: "0123456789abcdef".to_string(),
                    repository_root: "/repo/hidden".to_string(),
                }),
            })
            .await
            .unwrap());
        let environment: (String, String, String) = sqlx::query_as(
            "SELECT environment_kind, cwd, worktree_path
             FROM work_scope_environments WHERE work_scope_id = ?1",
        )
        .bind(scope.as_str())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(environment.0, "allocated_worktree");
        assert_eq!(
            environment.1,
            "/repo/hidden/.phoenix/worktrees/conv-cascade"
        );
        assert_eq!(
            environment.2,
            "/repo/hidden/.phoenix/worktrees/conv-cascade"
        );
        let staging_facts: (String, String) = sqlx::query_as(
            "SELECT staging_repo_root, staging_exact_oid
             FROM product_creation_jobs WHERE request_id = 'req-cascade'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(staging_facts.0, "/repo/hidden");
        assert_eq!(staging_facts.1, "0123456789abcdef");
        let repository_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM git_repositories")
            .fetch_one(db.pool())
            .await
            .unwrap();
        let attachment_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM work_scope_git_repositories")
                .fetch_one(db.pool())
                .await
                .unwrap();
        let locator_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM git_repository_locator_observations")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(repository_count, 0);
        assert_eq!(attachment_count, 0);
        assert_eq!(locator_count, 0);
        db.delete_conversation("conv-cascade").await.unwrap();
        let retained = db
            .get_product_creation_job("req-cascade")
            .await
            .unwrap()
            .expect("published creation receipt survives target deletion");
        assert_eq!(retained.product_conversation_id, product_id);
        assert_eq!(
            retained.published_conversation_id.as_deref(),
            Some("conv-cascade")
        );
        let replay = db
            .accept_product_creation("req-cascade", &intent("/repo/hidden", "owner"))
            .await
            .unwrap();
        let ProductCreationAcceptOutcome::Replayed(replay) = replay else {
            panic!("same creation intent must replay the retained receipt");
        };
        assert_eq!(replay.product_conversation_id, product_id);
        assert!(db
            .claim_next_product_creation(
                "worker-replay",
                "token-replay",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .is_none());
        assert!(matches!(
            db.accept_product_creation("req-cascade", &intent("/repo/hidden", "changed"))
                .await
                .unwrap(),
            ProductCreationAcceptOutcome::Conflict
        ));
    }

    #[tokio::test]
    async fn product_creation_cross_owner_rejected() {
        let db = Database::open_in_memory().await.unwrap();
        let shared_scope = WorkScopeId::new();
        db.accept_product_creation("req-a", &intent("/repo/a", "a"))
            .await
            .unwrap();
        let accepted_a = db.get_product_creation_job("req-a").await.unwrap().unwrap();
        let conv_a = published_conversation(
            "conv-a-owner",
            accepted_a.product_conversation_id.clone(),
            shared_scope.clone(),
            "/repo/a",
        );
        let claim_a = db
            .claim_next_product_creation(
                "worker-a",
                "token-a",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        advance_to_metadata(&db, "req-a", &claim_a.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-a".to_string(),
            claim: claim_a.claim,
            conversation: conv_a,
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::UnownedCwd {
                cwd: "/repo/a".to_string(),
            },
            git_publication: None,
        })
        .await
        .unwrap();
        db.accept_product_creation("req-b", &intent("/repo/b", "b"))
            .await
            .unwrap();
        let claim_b = db
            .claim_next_product_creation(
                "worker-b",
                "token-b",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted_b = db.get_product_creation_job("req-b").await.unwrap().unwrap();
        let conv_b = published_conversation(
            "conv-b-owner",
            accepted_b.product_conversation_id.clone(),
            shared_scope.clone(),
            "/repo/b",
        );
        advance_to_metadata(&db, "req-b", &claim_b.claim).await;
        let err = db
            .publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: "req-b".to_string(),
                claim: claim_b.claim,
                conversation: conv_b,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::UnownedCwd {
                    cwd: "/repo/b".to_string(),
                },
                git_publication: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Sqlx(_)));
    }

    #[tokio::test]
    async fn recent_management_roots_include_pre_creation_scope_and_current_project_locator() {
        let db = Database::open_in_memory().await.unwrap();
        let project = db.find_or_create_project("/repo/current").await.unwrap();
        let conversation = db
            .create_conversation_with_project(
                "pre-creation-recents",
                "pre-creation-recents",
                "/repo/current/.phoenix/worktrees/old",
                true,
                None,
                None,
                Some(&project.id),
                &ConvMode::Explore {
                    worktree_path: Some(
                        phoenix_core::domain::db_schema::NonEmptyString::new(
                            "/repo/current/.phoenix/worktrees/old",
                        )
                        .unwrap(),
                    ),
                    next_taskmd_id_hint: None,
                },
                None,
                None,
                None,
                LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        assert!(conversation.attached_work_scope_id.is_some());

        sqlx::query("UPDATE projects SET canonical_path = '/repo/moved' WHERE id = ?1")
            .bind(&project.id)
            .execute(db.pool())
            .await
            .unwrap();

        assert_eq!(
            db.recent_distinct_management_roots(5).await.unwrap(),
            vec!["/repo/moved".to_string()]
        );
    }

    #[tokio::test]
    async fn current_project_locator_wins_over_stale_creation_staging_root() {
        let db = Database::open_in_memory().await.unwrap();
        db.accept_product_creation("req-current-root", &intent("/repo/stale", "publish"))
            .await
            .unwrap();
        let claim = db
            .claim_next_product_creation(
                "worker-current-root",
                "token-current-root",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        let accepted = db
            .get_product_creation_job("req-current-root")
            .await
            .unwrap()
            .unwrap();
        let conversation_id = "conv-current-root";
        advance_to_metadata(&db, "req-current-root", &claim.claim).await;
        db.publish_product_creation_atomically(&ProductCreationPublishInput {
            request_id: "req-current-root".to_string(),
            claim: claim.claim,
            conversation: published_conversation(
                conversation_id,
                accepted.product_conversation_id,
                WorkScopeId::new(),
                "/repo/stale/.phoenix/worktrees/one",
            ),
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::AllocatedWorktree {
                cwd: "/repo/stale/.phoenix/worktrees/one".to_string(),
                worktree_path: "/repo/stale/.phoenix/worktrees/one".into(),
                branch_name: None,
                base_branch: None,
            },
            git_publication: Some(ProductCreationGitPublicationFacts {
                exact_checkout_oid: "stale-oid".to_string(),
                repository_root: "/repo/stale".to_string(),
            }),
        })
        .await
        .unwrap();
        sqlx::query(
            "UPDATE product_creation_jobs
             SET status = 'published', claim_worker_id = NULL, claim_token = NULL,
                 claim_lease_until_unix_micros = NULL, delivery_retry_at_unix_micros = NULL
             WHERE request_id = 'req-current-root'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let project = db.find_or_create_project("/repo/current").await.unwrap();
        sqlx::query("UPDATE conversations SET project_id = ?1 WHERE id = ?2")
            .bind(&project.id)
            .bind(conversation_id)
            .execute(db.pool())
            .await
            .unwrap();

        assert_eq!(
            db.recent_distinct_management_roots(5).await.unwrap(),
            vec!["/repo/current".to_string()]
        );
        let repositories: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM git_repositories")
            .fetch_one(db.pool())
            .await
            .unwrap();
        let attachments: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM work_scope_git_repositories")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(repositories, 0);
        assert_eq!(attachments, 0);
    }

    #[tokio::test]
    async fn product_creation_recent_management_roots_rank_by_support_then_recency() {
        let db = Database::open_in_memory().await.unwrap();
        for (idx, cwd) in [(1, "/repo/a"), (2, "/repo/b"), (3, "/repo/a")] {
            let req = format!("req-rec-{idx}");
            db.accept_product_creation(&req, &intent(cwd, "publish"))
                .await
                .unwrap();
            let claim = db
                .claim_next_product_creation(
                    &format!("worker-{idx}"),
                    &format!("token-{idx}"),
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            let accepted = db.get_product_creation_job(&req).await.unwrap().unwrap();
            let conv = published_conversation(
                &format!("conv-rec-{idx}"),
                accepted.product_conversation_id,
                WorkScopeId::new(),
                cwd,
            );
            advance_to_metadata(&db, &req, &claim.claim).await;
            db.publish_product_creation_atomically(&ProductCreationPublishInput {
                request_id: req,
                claim: claim.claim,
                conversation: conv,
                authority_kind: AuthorityKind::Work,
                environment: EnvironmentContext::AllocatedWorktree {
                    cwd: cwd.to_string(),
                    worktree_path: cwd.to_string(),
                    branch_name: None,
                    base_branch: None,
                },
                git_publication: Some(ProductCreationGitPublicationFacts {
                    exact_checkout_oid: format!("oid-{idx}"),
                    repository_root: cwd.to_string(),
                }),
            })
            .await
            .unwrap();
            sqlx::query(
                "UPDATE product_creation_jobs
                 SET status = 'published', claim_worker_id = NULL, claim_token = NULL,
                     claim_lease_until_unix_micros = NULL, delivery_retry_at_unix_micros = NULL
                 WHERE request_id = ?1",
            )
            .bind(format!("req-rec-{idx}"))
            .execute(db.pool())
            .await
            .unwrap();
            // test-timing-allow: recency ordering is the behavior under test and SQLite stores the publication wall clock.
            phoenix_time::timer::sleep(std::time::Duration::from_millis(2)).await;
        }
        let cwds = db.recent_distinct_management_roots(5).await.unwrap();
        assert_eq!(cwds, vec!["/repo/a".to_string(), "/repo/b".to_string()]);
    }
}
