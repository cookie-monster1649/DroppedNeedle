//! Fork: the keyless Deezer catalog leg the fork's stand-ins, provider
//! matches and Spotify library import read (`preview/catalog.rs`).
//! Upstream v3.5 dropped its own public Deezer calls (previews, artist
//! pictures, song links, barcode lookups) for iTunes; this keeps only the
//! catalog reads, through the executor at the `deezer` rate row.

use std::time::Duration;

use serde::Deserialize;

use super::PreviewClient;
use crate::RequestPriority;
use crate::client::{parse_base, unusable_base};
use crate::error::{MAX_RETRY_AFTER, ProviderError};
use crate::executor::{Answer, Backoff, Executor, Reply, Request, Spec, Url, standard_classify};

/// Live Deezer API origin.
pub const DEEZER_API_BASE: &str = "https://api.deezer.com";
/// The provider name Deezer errors carry, and its rate row.
pub const DEEZER: &str = "deezer";
/// Largest Deezer page read.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Deezer on the wire: an error object inside a 200 is read by its code (see
/// `classify`), and a 429 that names no wait rests five seconds.
pub static DEEZER_SPEC: Spec = Spec {
    source: DEEZER,
    health_key: DEEZER,
    timeout: Duration::from_secs(15),
    max_body: MAX_BODY_BYTES,
    retry_after_default: Backoff::Fixed(Duration::from_secs(5)),
    retry_after_cap: MAX_RETRY_AFTER,
    classify,
};

/// An answer that may be Deezer's error object rather than data.
#[derive(Debug, Deserialize)]
struct DeezerFault {
    /// The error, present when the answer is one.
    #[serde(default)]
    error: Option<DeezerFaultCode>,
}

/// Deezer's error object. Its code is what the classifier reads, so an object
/// without one fails decoding.
#[derive(Debug, Deserialize)]
struct DeezerFaultCode {
    /// Deezer's error number. 800 is "no data": the id names nothing.
    code: i64,
}

/// The Deezer hook over the standard rules. Deezer answers an error with a
/// 200 and an error object, so that body is read by its code first:
///
/// - 800, no data: [`ProviderError::NotFound`], which the lookups read as
///   absence.
/// - 4, quota: [`ProviderError::RateLimited`], paced and retried like a 429.
/// - any other code: [`ProviderError::BadRequest`] with the status, never
///   retried.
///
/// A 429 or a 5xx is standard, whatever its body says.
fn classify(answer: &Answer<'_>) -> Result<(), ProviderError> {
    let status = answer.reply.status();
    if status == 429 || status >= 500 {
        return standard_classify(answer);
    }
    let Ok(envelope) = answer.reply.json::<DeezerFault>() else {
        return standard_classify(answer);
    };
    let Some(error) = envelope.error else {
        return standard_classify(answer);
    };
    Err(match error.code {
        800 => ProviderError::NotFound { provider: DEEZER },
        4 => ProviderError::RateLimited {
            provider: DEEZER,
            retry_after: answer.retry_after(),
        },
        _ => ProviderError::BadRequest {
            provider: DEEZER,
            status,
        },
    })
}

/// The Deezer executor and origin a [`PreviewClient`] reads the catalog
/// through.
#[derive(Debug, Clone)]
pub(super) struct DeezerLeg {
    executor: Executor,
    base: Option<Url>,
}

impl DeezerLeg {
    /// The leg sending through `executor` to the origin at `base`.
    pub(super) fn new(executor: Executor, base: &str) -> Self {
        Self {
            executor,
            base: parse_base(base, DEEZER),
        }
    }
}

impl PreviewClient {
    /// One Deezer GET of `segments` under the origin, or `None` on a 404.
    pub(super) async fn deezer_get(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
        priority: RequestPriority,
    ) -> Result<Option<Reply>, ProviderError> {
        let leg = &self.deezer;
        let base = leg.base.as_ref().ok_or_else(|| unusable_base(DEEZER))?;
        let request = Request::get(base, segments, query).map_err(|_| unusable_base(DEEZER))?;
        match leg.executor.send(request, priority).await {
            Ok(reply) => Ok(Some(reply)),
            Err(ProviderError::NotFound { .. }) => Ok(None),
            Err(error) => {
                if matches!(
                    error,
                    ProviderError::Forbidden { .. } | ProviderError::BadRequest { .. }
                ) {
                    // The path and the search text, never a secret (Deezer's
                    // API is keyless).
                    let q = query
                        .iter()
                        .find(|(key, _)| *key == "q")
                        .map_or("", |(_, value)| *value);
                    tracing::warn!(
                        path = %format!("/{}", segments.join("/")),
                        q,
                        %error,
                        "deezer refused a request"
                    );
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::catalog::search_safe;

    fn classified(status: u16, body: &str) -> Result<(), ProviderError> {
        let reply = Reply::for_test(DEEZER, status, body);
        classify(&Answer {
            reply: &reply,
            now_unix: 0,
        })
    }

    #[test]
    fn deezer_error_codes_are_sorted() {
        let quota = r#"{"error":{"code":4,"type":"Exception","message":"Quota limit exceeded"}}"#;
        assert!(matches!(
            classified(200, quota),
            Err(ProviderError::RateLimited { .. })
        ));
        assert!(matches!(
            classified(200, r#"{"error":{"code":800,"message":"no data"}}"#),
            Err(ProviderError::NotFound { .. })
        ));
        assert!(matches!(
            classified(200, r#"{"error":{"code":600,"message":"Invalid query"}}"#),
            Err(ProviderError::BadRequest { status: 200, .. })
        ));
        assert!(matches!(
            classified(403, "<HTML>Access Denied</HTML>"),
            Err(ProviderError::Forbidden { .. })
        ));
        assert!(classified(200, r#"{"data":[]}"#).is_ok());
    }

    /// Deezer's edge refuses `(001)` in a search; brackets go.
    #[test]
    fn search_text_drops_brackets_and_quotes() {
        assert_eq!(search_safe(r#"No Sleep (001) "x""#), "No Sleep  001   x ");
        assert!(!search_safe("Bailando (1)").contains(['(', ')']));
    }
}
