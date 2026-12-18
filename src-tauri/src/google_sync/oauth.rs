use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::{Zeroize, Zeroizing};

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";

#[derive(Serialize, Deserialize)]
pub(super) struct ClientSettings {
    pub client_id: String,
    client_secret: String,
}

impl Drop for ClientSettings {
    fn drop(&mut self) {
        self.client_secret.zeroize();
    }
}

#[derive(Deserialize)]
pub(super) struct ClientFile {
    pub installed: ClientSettings,
}

impl ClientSettings {
    pub fn new(client_id: String, client_secret: String) -> Self {
        let client_secret = Zeroizing::new(client_secret);
        Self {
            client_id: client_id.trim().into(),
            client_secret: client_secret.trim().into(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.client_id.ends_with(".apps.googleusercontent.com")
            && self.client_id.len() > ".apps.googleusercontent.com".len()
            && self.client_id.len() <= 256
            && !self.client_id.contains(char::is_whitespace)
            && self.client_secret.len() <= 256
            && !self.client_secret.trim().is_empty()
        {
            Ok(())
        } else {
            Err(
                "Google Cloud의 데스크톱 앱용 OAuth 클라이언트 ID와 보안 비밀번호를 확인해 주세요"
                    .into(),
            )
        }
    }

    pub fn client_id_hint(&self) -> String {
        match self.client_id.strip_suffix(".apps.googleusercontent.com") {
            Some(prefix) if prefix.is_ascii() && prefix.len() > 6 => {
                format!("••••{}", &prefix[prefix.len() - 6..])
            }
            _ => "••••".into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Tokens {
    pub access: String,
    refresh: String,
    expires_at: u64,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.access.zeroize();
        self.refresh.zeroize();
    }
}

impl Tokens {
    pub fn expiring(&self, now: u64) -> bool {
        now.saturating_add(60_000) >= self.expires_at
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

impl TokenResponse {
    fn into_tokens(self, existing: Option<&Tokens>, now: u64) -> Result<Tokens, String> {
        let refresh = self
            .refresh_token
            .or_else(|| existing.map(|tokens| tokens.refresh.clone()))
            .filter(|token| !token.is_empty())
            .ok_or("자동 갱신 권한이 필요해요. Google 로그인을 다시 진행해 주세요")?;
        Ok(Tokens {
            access: self.access_token,
            refresh,
            expires_at: now.saturating_add(self.expires_in.saturating_mul(1000)),
        })
    }
}

pub(super) enum TokenError {
    Reconnect,
    Request,
}

impl TokenError {
    pub fn message(&self) -> String {
        match self {
            Self::Reconnect => "Google 로그인을 다시 진행해 주세요".into(),
            Self::Request => "Google 인증 서버에 연결하거나 인증을 완료하지 못했어요".into(),
        }
    }
}

pub(super) fn random_string() -> Result<String, String> {
    let mut random = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *random).map_err(|_| "보안 난수를 생성하지 못했어요")?;
    Ok(URL_SAFE_NO_PAD.encode(*random))
}

async fn token_request(
    http: &Client,
    endpoint: &str,
    client: &ClientSettings,
    fields: &[(&str, &str)],
) -> Result<TokenResponse, TokenError> {
    let mut params = fields.to_vec();
    params.extend([
        ("client_id", client.client_id.as_str()),
        ("client_secret", client.client_secret.as_str()),
    ]);
    let response = http
        .post(endpoint)
        .form(&params)
        .send()
        .await
        .map_err(|_| TokenError::Request)?;
    if !response.status().is_success() {
        #[derive(Deserialize)]
        struct Failure {
            error: String,
        }
        let revoked = response
            .json::<Failure>()
            .await
            .is_ok_and(|error| error.error == "invalid_grant");
        return Err(if revoked {
            TokenError::Reconnect
        } else {
            TokenError::Request
        });
    }
    response.json().await.map_err(|_| TokenError::Request)
}

async fn refresh_at(
    http: &Client,
    endpoint: &str,
    client: &ClientSettings,
    tokens: &Tokens,
) -> Result<Tokens, TokenError> {
    token_request(
        http,
        endpoint,
        client,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
        ],
    )
    .await?
    .into_tokens(Some(tokens), super::now_ms())
    .map_err(|_| TokenError::Request)
}

pub(super) async fn refresh(
    http: &Client,
    client: &ClientSettings,
    tokens: &Tokens,
) -> Result<Tokens, TokenError> {
    refresh_at(http, TOKEN_URL, client, tokens).await
}

fn parse_callback(target: &str, state: &str) -> Option<Result<Zeroizing<String>, String>> {
    if !target.starts_with("/oauth/callback?") {
        return None;
    }
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    let query: Vec<_> = url.query_pairs().collect();
    let mut states = query.iter().filter(|(key, _)| key == "state");
    if states.next().map(|(_, value)| value.as_ref()) != Some(state) || states.next().is_some() {
        return None;
    }
    let mut codes = query.iter().filter(|(key, _)| key == "code");
    match (codes.next(), codes.next()) {
        (Some((_, code)), None)
            if !code.is_empty() && !query.iter().any(|(key, _)| key == "error") =>
        {
            Some(Ok(Zeroizing::new(code.to_string())))
        }
        _ => Some(Err(
            "Google 로그인 승인이 취소됐거나 응답을 확인할 수 없어요".into(),
        )),
    }
}

async fn receive_callback(
    listener: tokio::net::TcpListener,
    state: &str,
) -> Result<Zeroizing<String>, String> {
    loop {
        let (mut connection, _) = listener
            .accept()
            .await
            .map_err(|_| "로그인 응답을 받을 수 없어요")?;
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            let mut request = Zeroizing::new(Vec::new());
            let mut chunk = Zeroizing::new([0u8; 1024]);
            while request.len() < 8192 {
                let len = connection.read(&mut *chunk).await.ok()?;
                if len == 0 {
                    return None;
                }
                request.extend_from_slice(&chunk[..len]);
                if request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let line = std::str::from_utf8(&request).ok()?.lines().next()?;
                    let mut fields = line.split_ascii_whitespace();
                    return match (fields.next(), fields.next()) {
                        (Some("GET"), Some(target)) => parse_callback(target, state),
                        _ => None,
                    };
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        let (status, message) = match &result {
            Some(Ok(_)) => ("200 OK", "로그인 응답을 받았어요. Challa로 돌아가 주세요."),
            Some(Err(_)) => (
                "400 Bad Request",
                "Google 로그인을 완료하지 못했어요. Challa로 돌아가 주세요.",
            ),
            None => ("404 Not Found", "로그인 요청을 확인할 수 없어요."),
        };
        let response = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{message}", message.len());
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            connection.write_all(response.as_bytes()),
        )
        .await;
        if let Some(result) = result {
            return result;
        }
    }
}

pub(super) async fn login(http: &Client, client: &ClientSettings) -> Result<Tokens, String> {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| "이 PC에서 Google 로그인 응답을 받을 포트를 열지 못했어요")?;
    let port = listener
        .local_addr()
        .map_err(|_| "로그인 응답 포트를 확인하지 못했어요")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}/oauth/callback");
    let state = Zeroizing::new(random_string()?);
    let verifier = Zeroizing::new(random_string()?);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse(AUTH_URL).map_err(|_| "Google 로그인 주소를 확인해 주세요")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", &redirect),
        ("response_type", "code"),
        ("scope", SCOPE),
        ("state", state.as_str()),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("access_type", "offline"),
        ("prompt", "consent select_account"),
    ]);
    use std::os::windows::process::CommandExt;
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url.as_str()])
        .creation_flags(0x08000000)
        .spawn()
        .map_err(|_| "기본 브라우저를 열지 못했어요")?;
    let code = tokio::time::timeout(Duration::from_secs(150), receive_callback(listener, &state))
        .await
        .map_err(|_| "Google 로그인 시간이 초과됐어요. 다시 시도해 주세요")??;
    token_request(
        http,
        TOKEN_URL,
        client,
        &[
            ("grant_type", "authorization_code"),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
            ("code", &code),
        ],
    )
    .await
    .map_err(|err| err.message())?
    .into_tokens(None, super::now_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_client_input_is_trimmed_validated_and_masked() -> Result<(), String> {
        let client = ClientSettings::new(
            "  desktop-example-direct.apps.googleusercontent.com  ".into(),
            "  fixture-value  ".into(),
        );
        client.validate()?;
        assert_eq!(
            client.client_id,
            "desktop-example-direct.apps.googleusercontent.com"
        );
        assert!(client.client_secret == "fixture-value");
        assert_eq!(client.client_id_hint(), "••••direct");
        for (id, input) in [
            ("invalid.example.com", "fixture-value"),
            (".apps.googleusercontent.com", "fixture-value"),
            ("invalid id.apps.googleusercontent.com", "fixture-value"),
            ("desktop-example.apps.googleusercontent.com", "   "),
        ] {
            assert!(ClientSettings::new(id.into(), input.into())
                .validate()
                .is_err());
        }
        Ok(())
    }

    #[test]
    fn callback_requires_expected_path_and_unique_state() {
        assert!(parse_callback("/wrong?state=abc&code=ok", "abc").is_none());
        assert!(parse_callback("/oauth/callback?state=wrong&code=ok", "abc").is_none());
        assert!(parse_callback("/oauth/callback?state=abc&state=abc&code=ok", "abc").is_none());
        assert!(matches!(
            parse_callback("/oauth/callback?error=access_denied&state=abc", "abc"),
            Some(Err(_))
        ));
        assert!(
            matches!(parse_callback("/oauth/callback?state=abc&code=a%2Bb", "abc"), Some(Ok(code)) if code.as_str() == "a+b")
        );
    }

    #[tokio::test]
    async fn refresh_and_dpapi_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut request = Vec::new();
            while !request
                .windows(b"refresh_token=fixture-refresh".len())
                .any(|part| part == b"refresh_token=fixture-refresh")
            {
                if socket.read_buf(&mut request).await? == 0 {
                    return Err(std::io::Error::other("Incomplete token request"));
                }
            }
            let body = r#"{"access_token":"renewed","expires_in":3600}"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await
        });
        let client = ClientSettings {
            client_id: "fixture".into(),
            client_secret: "fixture-secret".into(),
        };
        let tokens = Tokens {
            access: "expired".into(),
            refresh: "fixture-refresh".into(),
            expires_at: 0,
        };
        assert!(tokens.expiring(super::super::now_ms()));
        let http = Client::builder().timeout(Duration::from_secs(3)).build()?;
        let renewed = refresh_at(&http, &endpoint, &client, &tokens)
            .await
            .map_err(|err| err.message())?;
        server.await??;
        assert_eq!(renewed.access, "renewed");
        assert!(!renewed.expiring(super::super::now_ms()));
        let path = std::env::temp_dir().join(format!("challa-oauth-{}.dpapi", random_string()?));
        crate::storage::save_value(&path, &renewed)?;
        let encrypted = std::fs::read(&path)?;
        let restored =
            crate::storage::load_value::<Tokens>(&path)?.ok_or("Missing token fixture")?;
        std::fs::remove_file(path)?;
        assert!(!encrypted
            .windows(b"fixture-refresh".len())
            .any(|part| part == b"fixture-refresh"));
        assert_eq!(restored.refresh, "fixture-refresh");
        assert_eq!(restored.access, "renewed");
        Ok(())
    }
}
