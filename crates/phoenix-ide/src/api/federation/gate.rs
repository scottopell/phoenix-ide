use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use phoenix_core::domain::instance_identity::OwnerPassword;

pub(crate) const FEDERATION_REQUIRES_OWNER_PASSWORD: &str = "federation requires PHOENIX_PASSWORD";

/// Proof that this instance has an owner password configured.
///
/// The only constructor borrows an [`OwnerPassword`], so a passwordless
/// instance cannot hold one; every federation surface (owner management, peer
/// routes, outbound peer clients) requires this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FederationEnabled(());

impl FederationEnabled {
    #[must_use]
    fn for_owner_password(_password: &OwnerPassword) -> Self {
        Self(())
    }

    #[must_use]
    pub(in crate::api) fn from_configured(password: Option<&OwnerPassword>) -> Option<Self> {
        password.map(Self::for_owner_password)
    }
}

/// The single refusal every inbound federation route returns while no owner
/// password is configured.
pub(crate) fn refusal_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error_type": "forbidden",
            "error": FEDERATION_REQUIRES_OWNER_PASSWORD,
        })),
    )
        .into_response()
}

#[cfg(test)]
pub(crate) const TEST_OWNER_PASSWORD: &str = "test-owner-password";

#[cfg(test)]
pub(crate) fn test_federation() -> FederationEnabled {
    FederationEnabled::for_owner_password(
        &OwnerPassword::parse(TEST_OWNER_PASSWORD.to_owned()).expect("valid test password"),
    )
}

/// Configure the owner password on a test state and enable outbound
/// federation on its runtime.
#[cfg(test)]
pub(crate) fn enable_test_federation(state: &mut crate::api::AppState) {
    state.password =
        Some(OwnerPassword::parse(TEST_OWNER_PASSWORD.to_owned()).expect("valid test password"));
    state.runtime.enable_federation(test_federation());
}

#[cfg(test)]
mod tests;
