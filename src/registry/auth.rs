//! Anonymous bearer tokens, as described by the `WWW-Authenticate` header.

use serde::Deserialize;

use super::RegistryError;

/// Where and for what to request a token.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Challenge {
    pub realm: String,
    pub service: Option<String>,
    pub scope: Option<String>,
}

/// Parses `Bearer realm="...",service="...",scope="..."`. Returns `None` for
/// any other scheme.
pub(super) fn parse_bearer(header: &str) -> Option<Challenge> {
    let (scheme, mut rest) = header.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let (mut realm, mut service, mut scope) = (None, None, None);
    loop {
        rest = rest.trim_start_matches([' ', ',']);
        if rest.is_empty() {
            break;
        }
        let (key, after_key) = rest.split_once('=')?;
        let (value, after_value) = parse_value(after_key.trim_start())?;
        match key.trim().to_ascii_lowercase().as_str() {
            "realm" => realm = Some(value),
            "service" => service = Some(value),
            "scope" => scope = Some(value),
            _ => {}
        }
        rest = after_value;
    }
    Some(Challenge {
        realm: realm?,
        service,
        scope,
    })
}

/// Splits a token or quoted string from the rest of the header. A scope such as
/// `repository:a:pull,push` contains a comma inside its quotes.
fn parse_value(text: &str) -> Option<(String, &str)> {
    let Some(quoted) = text.strip_prefix('"') else {
        let end = text.find(',').unwrap_or(text.len());
        return Some((text[..end].trim_end().to_owned(), &text[end..]));
    };
    let mut value = String::new();
    let mut chars = quoted.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return Some((value, &quoted[index + 1..])),
            '\\' => value.push(chars.next()?.1),
            _ => value.push(c),
        }
    }
    None
}

/// Reads the token from the response of a token server.
pub(super) fn parse_token(body: &[u8]) -> Result<String, RegistryError> {
    #[derive(Deserialize)]
    struct TokenResponse {
        token: Option<String>,
        access_token: Option<String>,
    }

    let response: TokenResponse = serde_json::from_slice(body)
        .map_err(|error| RegistryError::Invalid(format!("token response: {error}")))?;
    response
        .token
        .or(response.access_token)
        .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| RegistryError::Invalid("token response without a usable token".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_hub_challenge() {
        let challenge = parse_bearer(
            r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/alpine:pull,push""#,
        )
        .unwrap();
        assert_eq!(challenge.realm, "https://auth.docker.io/token");
        assert_eq!(challenge.service.as_deref(), Some("registry.docker.io"));
        assert_eq!(
            challenge.scope.as_deref(),
            Some("repository:library/alpine:pull,push")
        );
    }

    #[test]
    fn accepts_other_spelling_and_order() {
        let challenge = parse_bearer(r#"bearer scope=aws , realm="https://a/\"t", x=y"#).unwrap();
        assert_eq!(challenge.realm, "https://a/\"t");
        assert_eq!(challenge.scope.as_deref(), Some("aws"));
        assert_eq!(challenge.service, None);
    }

    #[test]
    fn rejects_other_schemes_and_broken_headers() {
        for header in [
            "",
            "Bearer",
            r#"Basic realm="x""#,
            r#"Bearer service="x""#,
            r#"Bearer realm="unterminated"#,
            r#"Bearer realm="x\"#,
        ] {
            assert_eq!(parse_bearer(header), None, "{header}");
        }
    }

    #[test]
    fn reads_either_token_field() {
        assert_eq!(parse_token(br#"{"token":"a"}"#).unwrap(), "a");
        assert_eq!(parse_token(br#"{"access_token":"b"}"#).unwrap(), "b");
        for bad in [
            &b"{}"[..],
            b"not json",
            br#"{"token":""}"#,
            br#"{"token":"a\nb"}"#,
        ] {
            assert!(parse_token(bad).is_err());
        }
    }
}
