//! Signing in to a SwitchBot account once, to get what Irori needs from it: the API token and
//! secret key, and the Bluetooth key of each lock. The person signs in with the SwitchBot app, by
//! scanning a code, or with an email address and password.
//!
//! This is the API of SwitchBot's own app, which SwitchBot does not document. The steps and
//! constants are those of SwitchBot's command-line tool (`OpenWonderLabs/switchbot-openapi-cli`,
//! MIT) and, for the lock keys and the password, of pySwitchbot (MIT).
//!
//! The password and the sign-in tokens live only as long as the sign-in: they are not stored and
//! not logged, and no error repeats what SwitchBot answered, which could contain them.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit};
use irori_cloud::Secret;
use irori_cloud::reqwest::header::{AUTHORIZATION, HeaderValue};
use irori_cloud::reqwest::{self, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::ble::control::LockKey;
use crate::cloud::{self, Cloud, CloudError, DeviceList};
use crate::model::Family;
use crate::settings::Account;

/// What the extension keeps a sign-in under.
pub const KEY: &str = "account";

/// The client of a sign-in with a password, as pySwitchbot sends it.
const PASSWORD_CLIENT: &str = "5nnwmhmsa9xxskm14hd85lm9bm";
/// The service, client and address of a sign-in with the app, as SwitchBot's own tool sends them.
/// Nothing listens at the address: SwitchBot only checks that it is the registered one. The
/// secret and the key below are printed in that tool's public source, so they protect nothing.
const SCAN_SERVICE: &str = "switchbot";
const OAUTH_CLIENT: &str = "wrZlijGQevZHVyGeINSQGUVEHw";
const OAUTH_SECRET: &str = "aFDbbDdGiUSGCgRbCvAHpMNokcQDnIDbDhaVYbWWpRaZxuuwugR";
const OAUTH_REDIRECT: &str = "http://127.0.0.1:53245/callback";
const OAUTH_SCOPE: &str = "api_login";
/// What the account's API token and secret key come encrypted with: AES-128-CBC.
const TOKEN_KEY: &[u8; 16] = b"lrQ0OTvwp9RTsXxk";
const TOKEN_IV: &[u8; 16] = b"4mdN27rI3bk2LzWa";

/// The most of an answer that is read.
const MOST_ANSWER: usize = 1024 * 1024;

/// Where SwitchBot's servers are, and how long a scan is waited for.
#[derive(Debug, Clone)]
pub struct SignIn {
    http: reqwest::Client,
    product: &'static str,
    /// The account server.
    account: String,
    /// The home server, with `{region}` for the account's region.
    wonder: String,
    /// The documented API.
    api: String,
    /// The shortest time between two questions about a scan.
    poll: Duration,
    /// How long one wait for a scan lasts before the page is answered and asks again. Shorter than
    /// a reverse proxy lets a request take.
    wait: Duration,
    /// How long the locks' keys may be asked for in all. The page waits for the sign-in.
    keys_within: Duration,
}

/// Why there is no key for a lock.
enum NoKey {
    /// SwitchBot gives this account none.
    Refused,
    /// SwitchBot could not be asked.
    Unasked,
}

/// A sign-in as it's kept between runs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    token: String,
    secret: String,
    /// Each lock's key by its MAC address, as `key ID:encryption key`.
    #[serde(default)]
    lock_keys: BTreeMap<String, String>,
    /// The locks SwitchBot said it gives no key for, by MAC address: someone else's. Signing in
    /// again would not change that.
    #[serde(default)]
    keyless: BTreeSet<String>,
}

impl fmt::Debug for Saved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Saved(…)")
    }
}

impl Saved {
    pub fn account(&self) -> Account {
        Account {
            token: Secret::from(self.token.clone()),
            secret: Secret::from(self.secret.clone()),
        }
    }

    /// Whether SwitchBot said it gives this account no key for the lock `mac`.
    pub fn is_keyless(&self, mac: &str) -> bool {
        self.keyless.contains(mac)
    }

    pub fn keys(&self) -> impl Iterator<Item = (String, Result<LockKey, String>)> + '_ {
        self.lock_keys
            .iter()
            .map(|(mac, key)| (mac.clone(), key.parse()))
    }
}

/// What a sign-in brought.
#[derive(Debug)]
pub struct SignedIn {
    pub saved: Saved,
    pub cloud: Cloud,
    /// The account's devices, or why the API did not list them yet.
    pub list: Result<DeviceList, CloudError>,
    /// The names of the account's locks SwitchBot gave no key for.
    unkeyed: Vec<String>,
    /// The names of those SwitchBot could not be asked about.
    unasked: Vec<String>,
}

impl SignedIn {
    /// How it went, for the page.
    pub fn describe(&self) -> String {
        let count = |n: usize, one: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {one}s"),
        };
        let mut said = match &self.list {
            Ok(list) if list.remotes.is_empty() => format!(
                "Signed in. The account has {}. They are listed under \"+ Add device\".",
                count(list.devices.len(), "device")
            ),
            Ok(list) => format!(
                "Signed in. The account has {} and {}. They are listed under \"+ Add device\".",
                count(list.devices.len(), "device"),
                count(list.remotes.len(), "infrared remote")
            ),
            Err(CloudError::Unauthorized) => "Signed in, but SwitchBot does not accept API calls yet. The account's calls for today may be used up; Irori tries again.".into(),
            Err(why) => format!(
                "Signed in, but the devices could not be listed yet: {}. Irori tries again.",
                some_of(&why.describe(), 120)
            ),
        };
        if self.list.is_err() {
            said.push_str(" If the account has a lock, sign in again once the devices are listed, so that Irori gets the lock's Bluetooth key.");
        }
        if !self.saved.lock_keys.is_empty() {
            said.push_str(&format!(
                " Irori also got the Bluetooth key of {}.",
                count(self.saved.lock_keys.len(), "lock")
            ));
        }
        if !self.unkeyed.is_empty() {
            let names = some_of(&self.unkeyed.join(", "), 50);
            said.push_str(&format!(
                " SwitchBot gave no key for: {names}. Irori controls these through the cloud. Only the owner's account can get a lock's key."
            ));
        }
        if !self.unasked.is_empty() {
            let names = some_of(&self.unasked.join(", "), 50);
            said.push_str(&format!(
                " Irori could not reach SwitchBot for the key of: {names}. Sign in again to get it."
            ));
        }
        said
    }
}

/// The first `most` characters of `text`, so that an answer stays within what it may hold, in any
/// script.
fn some_of(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// A code for the SwitchBot app to scan. Whoever reads it can wait for the sign-in in Irori's
/// place, so it goes to the page that asked and nowhere else.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    /// What the QR code holds.
    pub qr: String,
    token: String,
    until: Instant,
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code(…)")
    }
}

/// What came of a code.
#[derive(Debug)]
pub enum Scan {
    /// Nothing yet: ask again.
    Waiting,
    /// It ran out before it was used.
    Expired,
    Done(Box<SignedIn>),
}

/// Why a step failed.
#[derive(Debug)]
enum Problem {
    /// SwitchBot said no, with its code or the HTTP status.
    Refused(i64),
    /// It could not be reached, or was busy.
    Unreachable,
    /// It answered something else than expected.
    Strange,
}

impl Problem {
    /// The step names itself, so one failed attempt tells what to look at.
    fn at(self, step: &str) -> String {
        match self {
            Problem::Refused(code) => format!("SwitchBot refused {step} (code {code})."),
            Problem::Unreachable => format!(
                "Irori could not reach SwitchBot for {step}. Check the internet connection and try again."
            ),
            Problem::Strange => format!("Irori did not understand SwitchBot's answer to {step}."),
        }
    }
}

const TOKEN_STEP: &str = "the request for the account's API token";
const REGION_STEP: &str = "the request for the account's region";
const APP_STEP: &str = "the sign-in with the app";
const ACCESS_STEP: &str = "the request for API access";

impl SignIn {
    pub fn new(product: &'static str) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: irori_cloud::client(product)?,
            product,
            account: "https://account.api.switchbot.net".into(),
            wonder: "https://wonderlabs.{region}.api.switchbot.net".into(),
            api: cloud::API.into(),
            poll: Duration::from_secs(2),
            wait: Duration::from_secs(25),
            keys_within: Duration::from_secs(20),
        })
    }

    /// The same, against a stand-in for all of SwitchBot's servers.
    #[cfg(test)]
    pub fn at(base: &str) -> Self {
        Self {
            account: base.into(),
            wonder: format!("{base}/{{region}}"),
            api: base.into(),
            poll: Duration::from_millis(20),
            wait: Duration::from_millis(200),
            keys_within: Duration::from_millis(300),
            ..Self::new("irori-switchbot-test").expect("a client")
        }
    }

    pub fn cloud(&self, account: Account) -> Result<Cloud, reqwest::Error> {
        Cloud::new(self.product, self.api.clone(), account)
    }

    /// Signs in with an email address and password. One attempt: SwitchBot may lock an account
    /// that fails several.
    pub async fn with_password(&self, email: &str, password: &str) -> Result<SignedIn, String> {
        let body = json!({
            "clientId": PASSWORD_CLIENT,
            "username": email,
            "password": password,
            "grantType": "password",
            "verifyCode": "",
        });
        let login = self
            .ask(&self.account, "/account/api/v1/user/login", None, body)
            .await
            .map_err(|problem| match problem {
                Problem::Refused(code) => format!(
                    "SwitchBot did not accept the email address and password (code {code}). If the account uses two-step verification, or signs in with Apple or Google, sign in with the SwitchBot app instead."
                ),
                problem => problem.at("the sign-in"),
            })?;
        let token =
            text(&login, "access_token").ok_or_else(|| Problem::Strange.at("the sign-in"))?;
        let region = self.region(&token).await?;
        // Which of the two tokens the API token is given for is not documented.
        match self.credentials(&token, &region).await {
            Ok(account) => self.gather(account, &region, &[&token]).await,
            Err(Problem::Refused(_)) => {
                let access = self.access(&token).await?;
                let account = self
                    .credentials(&access, &region)
                    .await
                    .map_err(|problem| problem.at(TOKEN_STEP))?;
                self.gather(account, &region, &[&token, &access]).await
            }
            Err(problem) => Err(problem.at(TOKEN_STEP)),
        }
    }

    /// A new code for the SwitchBot app.
    pub async fn code(&self) -> Result<Code, String> {
        const STEP: &str = "the request for a QR code";
        let body = self
            .ask(
                &self.account,
                "/account/api/v1/scanlogin/qrcode",
                None,
                json!({ "serviceID": SCAN_SERVICE }),
            )
            .await
            .map_err(|problem| problem.at(STEP))?;
        let (Some(qr), Some(token), Some(seconds)) = (
            text(&body, "qrContent").filter(|qr| qr.len() <= irori_protocol::MAX_ANSWER_QR),
            text(&body, "qrToken"),
            body.get("expiresIn").and_then(Value::as_u64),
        ) else {
            return Err(Problem::Strange.at(STEP));
        };
        Ok(Code {
            qr,
            token,
            until: Instant::now() + Duration::from_secs(seconds.min(3600)),
        })
    }

    /// Waits a while for the app to scan `code` and confirm, and then signs in.
    pub async fn scanned(&self, code: &Code) -> Result<Scan, String> {
        let until = Instant::now() + self.wait;
        loop {
            if Instant::now() >= code.until {
                return Ok(Scan::Expired);
            }
            match self.look(code).await {
                Ok(body) => match body.get("status").and_then(Value::as_i64) {
                    // Shown; scanned, not confirmed yet.
                    Some(1 | 2) => {}
                    Some(3) => {
                        let approved =
                            text(&body, "authCode").ok_or_else(|| Problem::Strange.at(APP_STEP))?;
                        return Ok(Scan::Done(Box::new(self.with_app(&approved).await?)));
                    }
                    Some(4 | 6 | 7) => return Ok(Scan::Expired),
                    Some(5) => {
                        return Err("The sign-in was cancelled in the SwitchBot app.".into());
                    }
                    _ => return Err(Problem::Strange.at(APP_STEP)),
                },
                // One question lost on the way doesn't end the wait.
                Err(Problem::Unreachable) => {}
                Err(problem) => return Err(problem.at(APP_STEP)),
            }
            if Instant::now() + self.poll >= until {
                return Ok(Scan::Waiting);
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    async fn look(&self, code: &Code) -> Result<Value, Problem> {
        let request = self
            .http
            .get(format!("{}/account/api/v1/scanlogin/status", self.account))
            .query(&[("qrToken", code.token.as_str())]);
        enveloped(answer(request).await?)
    }

    /// The app confirmed: `approved` is good for one sign-in.
    async fn with_app(&self, approved: &str) -> Result<SignedIn, String> {
        let body = self
            .ask(
                &self.account,
                "/account/api/v1/scanlogin/token",
                None,
                json!({ "serviceID": SCAN_SERVICE, "authCode": approved }),
            )
            .await
            .map_err(|problem| problem.at(APP_STEP))?;
        let token = text(&body, "accessToken")
            .or_else(|| text(&body, "access_token"))
            .ok_or_else(|| Problem::Strange.at(APP_STEP))?;
        let access = self.access(&token).await?;
        let region = self.region(&access).await?;
        let account = self
            .credentials(&access, &region)
            .await
            .map_err(|problem| problem.at(TOKEN_STEP))?;
        self.gather(account, &region, &[&access, &token]).await
    }

    /// Trades the token of a sign-in for one with access to the account's API token.
    async fn access(&self, token: &str) -> Result<String, String> {
        let granted = self
            .ask(
                &self.account,
                "/merchant/v1/oauth/code",
                Some(token),
                json!({
                    "clientId": OAUTH_CLIENT,
                    "redirectUri": OAUTH_REDIRECT,
                    "responseType": "code",
                    "scope": OAUTH_SCOPE,
                    "state": random_hex(),
                    "deviceId": random_hex(),
                    "model": "Irori",
                    "deviceName": "Irori",
                }),
            )
            .await
            .map_err(|problem| problem.at(ACCESS_STEP))?;
        let code = text(&granted, "code").ok_or_else(|| Problem::Strange.at(ACCESS_STEP))?;
        let request = self
            .http
            .post(format!("{}/merchant/v1/oauth/token", self.account))
            .form(&[
                ("client_id", OAUTH_CLIENT),
                ("client_secret", OAUTH_SECRET),
                ("redirect_uri", OAUTH_REDIRECT),
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
            ]);
        let body = answer(request)
            .await
            .map_err(|problem| problem.at(ACCESS_STEP))?;
        // Plain or in SwitchBot's envelope.
        text(&body, "access_token")
            .or_else(|| text(body.get("body")?, "access_token"))
            .ok_or_else(|| Problem::Strange.at(ACCESS_STEP))
    }

    /// The account's region: `us`, `eu`, `ap` and so on. It becomes part of a host name, so
    /// anything but a short word is refused.
    async fn region(&self, token: &str) -> Result<String, String> {
        let body = self
            .ask(
                &self.account,
                "/account/api/v1/user/userinfo",
                Some(token),
                json!({}),
            )
            .await
            .map_err(|problem| problem.at(REGION_STEP))?;
        let region = text(&body, "botRegion").unwrap_or_else(|| "us".into());
        if region.len() > 20
            || !region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(Problem::Strange.at(REGION_STEP));
        }
        Ok(region)
    }

    /// The account's API token and secret key, as they are: only `get` is ever asked, since a new
    /// token would lock out every other app that uses this one.
    async fn credentials(&self, token: &str, region: &str) -> Result<Account, Problem> {
        let body = self
            .ask(
                &self.wonder.replace("{region}", region),
                "/wonder/openapi/openUser/token",
                Some(token),
                json!({ "operation": "get", "version": 2 }),
            )
            .await?;
        let secret = |key: &str| {
            text(&body, key)
                .and_then(|text| decrypt(&text))
                .map(Secret::from)
                .ok_or(Problem::Strange)
        };
        Ok(Account {
            token: secret("token")?,
            secret: secret("secretKey")?,
        })
    }

    /// With the account's token: its devices, and the key of each lock. A lock without one is
    /// controlled through the cloud, so it's named and the sign-in stands.
    async fn gather(
        &self,
        account: Account,
        region: &str,
        tokens: &[&str],
    ) -> Result<SignedIn, String> {
        let mut saved = Saved {
            token: account.token.expose().to_owned(),
            secret: account.secret.expose().to_owned(),
            lock_keys: BTreeMap::new(),
            keyless: BTreeSet::new(),
        };
        let cloud = self
            .cloud(account)
            .map_err(|error| format!("Irori has no HTTPS client: {error}"))?;
        let list = cloud.devices().await;
        let (mut unkeyed, mut unasked) = (Vec::new(), Vec::new());
        let until = Instant::now() + self.keys_within;
        for device in list.iter().flat_map(|list| &list.devices) {
            if !matches!(Family::of(&device.device_type), Some(Family::Lock { .. })) {
                continue;
            }
            match self.lock_key(&device.id, region, tokens, until).await {
                Ok(key) => {
                    saved.lock_keys.insert(device.id.clone(), key);
                }
                Err(NoKey::Refused) => {
                    saved.keyless.insert(device.id.clone());
                    unkeyed.push(device.name.clone());
                }
                Err(NoKey::Unasked) => unasked.push(device.name.clone()),
            }
        }
        Ok(SignedIn {
            saved,
            cloud,
            list,
            unkeyed,
            unasked,
        })
    }

    /// The key of the lock `mac`. A request that doesn't reach SwitchBot is made again, until
    /// `until`.
    async fn lock_key(
        &self,
        mac: &str,
        region: &str,
        tokens: &[&str],
        until: Instant,
    ) -> Result<String, NoKey> {
        let mut none = NoKey::Refused;
        for token in tokens {
            let why = loop {
                if Instant::now() >= until {
                    break Problem::Unreachable;
                }
                let asked = self
                    .ask(
                        &self.wonder.replace("{region}", region),
                        "/wonder/keys/v1/communicate",
                        Some(token),
                        json!({ "device_mac": mac, "keyType": "user" }),
                    )
                    .await;
                match asked {
                    Ok(body) => {
                        let key = body.get("communicationKey").and_then(|key| {
                            Some(format!("{}:{}", text(key, "keyId")?, text(key, "key")?))
                        });
                        match key {
                            Some(key) if key.parse::<LockKey>().is_ok() => return Ok(key),
                            _ => break Problem::Strange,
                        }
                    }
                    Err(Problem::Unreachable) => tokio::time::sleep(self.poll).await,
                    Err(problem) => break problem,
                }
            };
            if matches!(why, Problem::Unreachable) {
                none = NoKey::Unasked;
            }
            tracing::warn!(
                "no key for the lock {mac}: {}",
                why.at("the request for it")
            );
        }
        Err(none)
    }

    async fn ask(
        &self,
        base: &str,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<Value, Problem> {
        let mut request = self.http.post(format!("{base}{path}")).json(&body);
        if let Some(token) = token {
            // Marked sensitive, so no debug output of the request can show it.
            let mut token = HeaderValue::from_str(token).map_err(|_| Problem::Strange)?;
            token.set_sensitive(true);
            request = request.header(AUTHORIZATION, token);
        }
        enveloped(answer(request).await?)
    }
}

/// Sends a request and reads the JSON it's answered with.
async fn answer(request: reqwest::RequestBuilder) -> Result<Value, Problem> {
    let response = request.send().await.map_err(|_| Problem::Unreachable)?;
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(Problem::Unreachable);
    }
    if !status.is_success() {
        return Err(Problem::Refused(status.as_u16().into()));
    }
    let body = irori_cloud::read_up_to(response, MOST_ANSWER)
        .await
        .ok_or(Problem::Unreachable)?;
    serde_json::from_slice(&body).map_err(|_| Problem::Strange)
}

/// What's inside SwitchBot's envelope, when it says the request went well.
fn enveloped(mut answer: Value) -> Result<Value, Problem> {
    match answer.get("statusCode").and_then(Value::as_i64) {
        Some(100) => Ok(answer.get_mut("body").map(Value::take).unwrap_or_default()),
        Some(code) => Err(Problem::Refused(code)),
        None => Err(Problem::Strange),
    }
}

fn text(body: &Value, key: &str) -> Option<String> {
    body.get(key)?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// A value that only has to differ from the last one.
fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    hex(&bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The API token or the secret key, which SwitchBot sends as AES-128-CBC in hexadecimal. What
/// comes out is bytes, and the token people see in the app is those bytes in hexadecimal.
fn decrypt(text: &str) -> Option<String> {
    let bytes: Vec<u8> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok().filter(|p| p.len() == 2)?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect::<Option<_>>()?;
    let (blocks, rest) = bytes.as_chunks::<16>();
    if blocks.is_empty() || !rest.is_empty() {
        return None;
    }
    let cipher = Aes128::new(TOKEN_KEY.into());
    let mut before = TOKEN_IV;
    let mut plain = Vec::with_capacity(bytes.len());
    for block in blocks {
        let mut out = aes::Block::clone_from_slice(block);
        cipher.decrypt_block(&mut out);
        plain.extend(out.iter().zip(before).map(|(a, b)| a ^ b));
        before = block;
    }
    // The last byte says how many were added to fill the last block.
    let added = usize::from(*plain.last()?);
    let end = plain.len().checked_sub(added)?;
    if !(1..=16).contains(&added)
        || end == 0
        || plain[end..].iter().any(|b| usize::from(*b) != added)
    {
        return None;
    }
    Some(hex(&plain[..end]))
}

#[cfg(test)]
pub mod tests {
    use aes::cipher::BlockEncrypt;

    use super::*;

    /// As SwitchBot sends a token: `hex` is what the app shows.
    pub fn encrypted(plain: &[u8]) -> String {
        let cipher = Aes128::new(TOKEN_KEY.into());
        let added = 16 - plain.len() % 16;
        let mut padded = plain.to_vec();
        padded.extend(std::iter::repeat_n(added as u8, added));
        let mut before = TOKEN_IV.to_vec();
        let mut out = Vec::new();
        for block in padded.as_chunks::<16>().0 {
            let mixed: Vec<u8> = block.iter().zip(&before).map(|(a, b)| a ^ b).collect();
            let mut block = aes::Block::clone_from_slice(&mixed);
            cipher.encrypt_block(&mut block);
            before = block.to_vec();
            out.extend_from_slice(&before);
        }
        hex(&out)
    }

    /// However many locks have no key, and whatever they're called, how it went can be shown.
    #[test]
    fn how_it_went_fits_an_answer() {
        let account = Account {
            token: Secret::from("t".to_owned()),
            secret: Secret::from("s".to_owned()),
        };
        let signed = SignedIn {
            saved: Saved {
                token: "t".into(),
                secret: "s".into(),
                lock_keys: BTreeMap::from([("AABBCCDDEEFF".into(), "5a:00".into())]),
                keyless: BTreeSet::new(),
            },
            cloud: SignIn::at("http://127.0.0.1:9")
                .cloud(account)
                .expect("a client"),
            list: Ok(DeviceList::default()),
            unkeyed: vec!["🔒玄関の鍵".repeat(20); 40],
            unasked: vec!["🔒".repeat(200)],
        };
        let said = irori_protocol::ActionAnswer::said(signed.describe());
        assert!(said.fits(), "{said:?}");
    }

    /// The ciphertext was made with `openssl enc -aes-128-cbc`, not with the code above.
    #[test]
    fn a_token_is_decrypted_to_the_hexadecimal_the_app_shows() {
        assert_eq!(
            decrypt("c9597373fafd3ad2f7ccf0d80c1af4eff0a6b51785e2e1ba9390cf212ce1056b").as_deref(),
            Some("00112233445566778899aabbccddeeff0102")
        );
        assert_eq!(
            decrypt(&encrypted(&[0xab; 48])),
            Some("ab".repeat(48)),
            "a whole number of blocks"
        );
        for bad in ["", "zz", "abc", "00", &"00".repeat(16), "é"] {
            assert_eq!(decrypt(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_kept_sign_in_and_a_code_are_never_printed() {
        let saved = Saved {
            token: "tok".into(),
            secret: "sec".into(),
            lock_keys: BTreeMap::from([("AABBCCDDEE03".into(), "5a:00".into())]),
            keyless: BTreeSet::new(),
        };
        assert_eq!(format!("{saved:?}"), "Saved(…)");
        let code = Code {
            qr: "https://x?t=abc".into(),
            token: "abc".into(),
            until: Instant::now(),
        };
        assert_eq!(format!("{code:?}"), "Code(…)");
    }
}
