//! What the CalDAV and JMAP clients share when reading Stalwart's answers.

use crate::error::ToolError;

/// Largest response body read from Stalwart.
pub(crate) const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// The response body as text, refused when it is larger than
/// `MAX_RESPONSE_BYTES` or not UTF-8.
pub(crate) async fn read_capped(mut resp: reqwest::Response) -> Result<String, ToolError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| ToolError::Upstream)? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            tracing::warn!("Stalwart response larger than the limit; refused");
            return Err(ToolError::Upstream);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| ToolError::Upstream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn response_bodies_are_capped() {
        let big = reqwest::Response::from(http::Response::new("x".repeat(MAX_RESPONSE_BYTES + 1)));
        assert_eq!(read_capped(big).await, Err(ToolError::Upstream));
        let small = reqwest::Response::from(http::Response::new("ok".to_string()));
        assert_eq!(read_capped(small).await.as_deref(), Ok("ok"));
    }
}
