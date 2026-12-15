use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

use crate::config::Session;

use super::client::{normalize_server_url, Client, Unauthorized};

#[derive(Serialize)]
struct AuthRequest<'a> {
    #[serde(rename = "Username")]
    username: &'a str,
    #[serde(rename = "Pw")]
    password: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthResponse {
    access_token: String,
    user: AuthUser,
    #[serde(default)]
    server_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AuthUser {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    server_id: Option<String>,
}

/// Authenticates against `POST /Users/AuthenticateByName` and returns a storable session.
pub async fn login(server_url: &str, username: &str, password: &str) -> Result<Session> {
    let server_url = normalize_server_url(server_url);
    let parsed_url =
        reqwest::Url::parse(&server_url).map_err(|_| anyhow!("Enter a valid server URL."))?;
    if parsed_url.host_str().is_none() {
        return Err(anyhow!("Enter a valid server URL."));
    }

    let client = Client::new(&server_url, None, None)?;
    let request = AuthRequest { username, password };

    let response: AuthResponse = match client
        .post_json("/Users/AuthenticateByName", &request)
        .await
    {
        Ok(response) => response,
        Err(err) if err.downcast_ref::<Unauthorized>().is_some() => {
            return Err(anyhow!("Incorrect username or password."));
        }
        Err(err) => return Err(err),
    };

    let server_id = response
        .server_id
        .or_else(|| response.user.server_id.clone())
        .unwrap_or_default();
    let display_name = response.user.name.unwrap_or_else(|| username.to_string());

    Ok(Session {
        server_url,
        access_token: response.access_token,
        user_id: response.user.id,
        server_id,
        username: display_name,
    })
}
