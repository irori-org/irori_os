//! What the extension can be told: the tunnel's token, and nothing else. Which address leads to
//! Irori is set in Cloudflare, and `cloudflared` is told it from there.

use base64::Engine as _;
use irori_cloud::Secret;
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Token of the tunnel, from the Cloudflare dashboard. The install command that Cloudflare
    /// shows for the tunnel ends with it; you can paste the whole command. Anyone who has the
    /// token can run the tunnel, so treat it as a password.
    #[schemars(title = "Tunnel token")]
    pub token: Secret,
}

/// What a tunnel's token holds. Read only to tell a token from something else pasted by mistake.
#[derive(Deserialize)]
struct Inside {
    #[serde(rename = "a")]
    _account: String,
    #[serde(rename = "t")]
    _tunnel: String,
    #[serde(rename = "s")]
    _secret: String,
}

impl Settings {
    /// The token on its own, out of what was pasted. The error never repeats any of it.
    pub fn token(&self) -> Result<Secret, String> {
        let token = self
            .token
            .expose()
            .split_whitespace()
            .last()
            .unwrap_or_default();
        let inside = base64::engine::general_purpose::STANDARD
            .decode(token)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Inside>(&bytes).ok());
        if inside.is_none() {
            return Err(
                "the tunnel token is not valid. In the Cloudflare dashboard, open the tunnel, \
                 copy the install command, and paste it in the settings of this extension"
                    .into(),
            );
        }
        Ok(Secret::from(token.to_owned()))
    }
}

#[cfg(test)]
pub(crate) fn made_up_token() -> String {
    base64::engine::general_purpose::STANDARD
        .encode(r#"{"a":"account","t":"00000000-0000-4000-8000-000000000000","s":"c2VjcmV0"}"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pasted(text: &str) -> Result<Secret, String> {
        Settings {
            token: Secret::from(text.to_owned()),
        }
        .token()
    }

    #[test]
    fn a_token_is_taken_alone_or_out_of_the_command_it_came_in() {
        let token = made_up_token();
        for text in [
            token.clone(),
            format!("sudo cloudflared service install {token}\n"),
            format!("cloudflared tunnel run --token {token}"),
        ] {
            assert_eq!(pasted(&text).expect("a token").expose(), token);
        }
    }

    #[test]
    fn something_else_is_refused_without_being_repeated() {
        for text in ["", "hunter2", "aHVudGVyMg==", "eyJhIjoiYWNjb3VudCJ9"] {
            let error = pasted(text).expect_err("not a token");
            assert!(text.is_empty() || !error.contains(text), "{error}");
        }
    }
}
