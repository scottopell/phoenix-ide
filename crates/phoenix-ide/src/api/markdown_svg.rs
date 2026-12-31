use super::auth::OwnerAuthenticated;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;

pub(super) async fn validate_static_svg(
    _: OwnerAuthenticated,
    body: Result<Bytes, BytesRejection>,
) -> Result<impl IntoResponse, (StatusCode, &'static str)> {
    let body = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                "SVG exceeds the 2 MiB byte limit.",
            )
        } else {
            (StatusCode::BAD_REQUEST, "Unable to read SVG request body.")
        }
    })?;
    let svg =
        phoenix_svg::validate(&body).map_err(|error| (StatusCode::BAD_REQUEST, error.message))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=visualization.svg",
            ),
            (header::CACHE_CONTROL, "private, no-store"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "same-origin",
            ),
        ],
        svg.into_bytes(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::handlers::hard_delete_cascade_tests::make_test_state;
    use crate::api::{create_router, AppState};
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use axum::response::Response;
    use axum::Router;
    use phoenix_core::domain::instance_identity::OwnerPassword;
    use std::convert::Infallible;
    use tower::ServiceExt as _;

    const PATH: &str = "/api/markdown/static-svg";
    const PASSWORD: &str = "markdown-svg-password";
    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 50\">\r\n  <text>café</text>\r\n</svg>\n";

    async fn owner_state() -> AppState {
        let mut state = make_test_state().await;
        state.password = Some(OwnerPassword::parse(PASSWORD.into()).unwrap());
        state
    }

    async fn post(router: &Router, body: Body, bearer: Option<&str>) -> Response {
        let mut request = Request::post(PATH);
        if let Some(bearer) = bearer {
            request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
        }
        router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn returns_exact_svg_as_a_sandboxed_attachment() {
        let router = create_router(owner_state().await);
        let response = post(&router, Body::from(SVG), Some(PASSWORD)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "image/svg+xml");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "sandbox; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"
        );
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=visualization.svg"
        );
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
        let body = to_bytes(response.into_body(), phoenix_svg::MAX_BYTES)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), SVG.as_bytes());

        let get = router
            .oneshot(
                Request::get(PATH)
                    .header(header::AUTHORIZATION, format!("Bearer {PASSWORD}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn rejects_without_echoing_source() {
        let router = create_router(owner_state().await);
        let rejected: &[&[u8]] = &[
            b"<svg><private-markup>",
            b"<svg>private-markup\xff</svg>",
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><script>private-markup</script></svg>"#,
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><use href="https://example.test/private-markup"/></svg>"#,
            br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20000 10"><text>private-markup</text></svg>"#,
        ];
        for &source in rejected {
            let response = post(&router, Body::from(source), Some(PASSWORD)).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
            let body = to_bytes(response.into_body(), 256).await.unwrap();
            let message = std::str::from_utf8(&body).unwrap();
            assert!(!message.is_empty());
            assert!(!message.contains("private-markup"));
            assert!(!message.contains("<svg"));
        }
    }

    #[tokio::test]
    async fn caps_the_request_body_at_the_validator_limit() {
        let router = create_router(owner_state().await);
        let mut padded = SVG.as_bytes().to_vec();
        padded.resize(phoenix_svg::MAX_BYTES, b' ');
        let padded = Bytes::from(padded);
        let exact = post(&router, Body::from(padded.clone()), Some(PASSWORD)).await;
        assert_eq!(exact.status(), StatusCode::OK);

        let stream =
            futures::stream::iter([Ok::<_, Infallible>(padded), Ok(Bytes::from_static(b" "))]);
        let excess = post(&router, Body::from_stream(stream), Some(PASSWORD)).await;
        assert_eq!(excess.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = to_bytes(excess.into_body(), 256).await.unwrap();
        assert_eq!(body.as_ref(), b"SVG exceeds the 2 MiB byte limit.");
    }

    #[tokio::test]
    async fn owner_auth_required_and_share_token_is_not_an_owner_credential() {
        let state = owner_state().await;
        state
            .db
            .create_conversation("shared", "Shared", "/tmp", true, None, None)
            .await
            .unwrap();
        let share = state.db.create_share_token("shared").await.unwrap();
        let router = create_router(state);
        for bearer in [None, Some(share.as_str())] {
            let response = post(&router, Body::from(SVG), bearer).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
}
