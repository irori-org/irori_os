//! Extensions, including the uninstall menu, and the built-in toggles.

use irori_client::{CatalogEntry, Client, Home, InspectedPackage, Origin};
use irori_types::{Permissions, WithoutSignIn};
use serde_json::{Map, Value, json};

use super::args::{ExtensionsCmd, HelperKind, HelperSettings, HelpersCmd, Remote, ToggleCmd};
use super::connect::{self, seg};
use super::output::{self, explain};
use super::prompt;

const FULL_ACCESS: &str = "has full access to this machine. It can download and run other \
     programs, the same as a terminal. Install it only if that is what you want.";

const EXPOSE: &str = "makes Irori reachable from the internet. Install it only if that is what \
     you want.";

fn err(error: irori_client::Error) -> String {
    explain(&error)
}

pub async fn extensions(remote: &Remote, cmd: ExtensionsCmd) -> Result<(), String> {
    let link = connect::connect(remote)?;
    match cmd {
        ExtensionsCmd::List { installed } => {
            let mut catalog = link
                .client
                .get::<Vec<CatalogEntry>>("/api/catalog")
                .await
                .map_err(err)?;
            if installed {
                catalog.retain(|entry| entry.installed);
            }
            output::show(link.json, &catalog, || print_catalog(&catalog))
        }
        ExtensionsCmd::Show { id } => {
            let catalog = link
                .client
                .get::<Vec<CatalogEntry>>("/api/catalog")
                .await
                .map_err(err)?;
            let entry = find(&catalog, &id)?;
            output::show(link.json, entry, || {
                print_catalog(std::slice::from_ref(entry));
                for line in origin_lines(&entry.origin) {
                    println!("{line}");
                }
            })
        }
        ExtensionsCmd::Install {
            id,
            update,
            approve_full_access,
        } => {
            let catalog = link
                .client
                .get::<Vec<CatalogEntry>>("/api/catalog")
                .await
                .map_err(err)?;
            let entry = find(&catalog, &id)?;
            if let Some(why) = &entry.unavailable {
                return Err(format!("{} was not installed. {why}", entry.name));
            }
            let offer = offer(entry);
            let approved = approve(&offer, approve_full_access, link.yes, link.json)?;
            if !approved {
                return output::done(link.json, "did not install it");
            }
            let body = json!({
                "approve_full_access": offer.needs_approval() || approve_full_access,
                "update": update,
                "version": entry.version,
                "permissions": offer.permissions,
                "without_sign_in": offer.without_sign_in,
            });
            link.client
                .empty_slow(
                    reqwest::Method::POST,
                    &format!("/api/extensions/{}/install", seg(&id)?),
                    Some(&body),
                )
                .await
                .map_err(err)?;
            let verb = if update { "updated" } else { "installed" };
            output::done(link.json, &format!("{verb} {id}"))
        }
        ExtensionsCmd::InstallUrl {
            url,
            approve_full_access,
        } => install_url(&link.client, &url, approve_full_access, link.yes, link.json).await,
        ExtensionsCmd::Uninstall { id, forget } => {
            uninstall(&link.client, id, forget, link.json, link.yes).await
        }
        ExtensionsCmd::Settings { id, file } => {
            let text = std::fs::read_to_string(&file)
                .map_err(|error| format!("could not read {}: {error}", file.display()))?;
            let body: Value = serde_json::from_str(&text)
                .map_err(|error| format!("that file is not JSON: {error}"))?;
            if !body.is_object() {
                return Err("settings are a JSON object".to_owned());
            }
            link.client
                .empty(
                    reqwest::Method::POST,
                    &format!("/api/extensions/{}/settings", seg(&id)?),
                    Some(&body),
                )
                .await
                .map_err(err)?;
            output::done(link.json, &format!("saved settings for {id}"))
        }
        ExtensionsCmd::Secret { id, key, stdin } => {
            let value = prompt::password("Secret: ", stdin)?;
            let path: Vec<&str> = key.split('/').filter(|part| !part.is_empty()).collect();
            let body = json!({ "path": path, "value": value });
            link.client
                .empty(
                    reqwest::Method::PUT,
                    &format!("/api/extensions/{}/secrets", seg(&id)?),
                    Some(&body),
                )
                .await
                .map_err(err)?;
            output::done(link.json, &format!("gave {id} the secret"))
        }
        ExtensionsCmd::Action { id, action, stop } => {
            let method = if stop {
                reqwest::Method::DELETE
            } else {
                reqwest::Method::POST
            };
            link.client
                .empty(
                    method,
                    &format!("/api/extensions/{}/actions/{}", seg(&id)?, seg(&action)?),
                    None::<&()>,
                )
                .await
                .map_err(err)?;
            let verb = if stop { "stopped" } else { "started" };
            output::done(link.json, &format!("{verb} {action}"))
        }
        ExtensionsCmd::History {
            id,
            import,
            import_energy,
        } => history(&link.client, &id, import, import_energy, link.json).await,
        ExtensionsCmd::Log { id, follow } => follow_log(&link.client, &id, follow, link.json).await,
    }
}

/// Lists what can be imported, or imports it: one sensor at a time, going on past one that
/// fails and ending in an error if any did.
async fn history(
    client: &Client,
    id: &str,
    mut import: Vec<String>,
    energy: bool,
    json: bool,
) -> Result<(), String> {
    let path = format!("/api/extensions/{}/history", seg(id)?);
    let listed = client.get::<Value>(&path).await.map_err(err)?;
    let sensors = listed["entities"].as_array().cloned().unwrap_or_default();
    let said = |sensor: &Value, key: &str| sensor[key].as_str().unwrap_or("").to_owned();
    if import.is_empty() && !energy {
        return output::show(json, &listed, || {
            for sensor in &sensors {
                println!(
                    "{}\t{}\t{}\t{}",
                    said(sensor, "entity_id"),
                    said(sensor, "name"),
                    said(sensor, "unit"),
                    match sensor["since"].as_str() {
                        Some(since) => format!("since {since}"),
                        None => "nothing yet".to_owned(),
                    }
                );
            }
        });
    }
    if energy {
        for sensor in &sensors {
            let entity = said(sensor, "entity_id");
            if sensor["device_class"] == "energy"
                && sensor["state_class"] != "measurement"
                && !import.contains(&entity)
            {
                import.push(entity);
            }
        }
    }
    let mut results = Vec::new();
    let mut failed = 0;
    for entity in import {
        // It reads years of hours: no deadline.
        let result = match client
            .post_slow::<Value>(&path, &json!({ "entity_id": entity }))
            .await
        {
            Ok(result) => result,
            Err(error) => {
                failed += 1;
                json!({ "entity_id": entity, "error": err(error) })
            }
        };
        if !json {
            match result["error"].as_str() {
                Some(why) => eprintln!("{entity}: {why}"),
                None => println!("{entity}\t{} hours", result["hours"]),
            }
        }
        results.push(result);
    }
    output::show(json, &results, || {
        if results.is_empty() {
            println!("there are no energy sensors to import");
        }
    })?;
    match failed {
        0 => Ok(()),
        1 => Err("1 sensor was not imported in full".to_owned()),
        n => Err(format!("{n} sensors were not imported in full")),
    }
}

fn find<'a>(catalog: &'a [CatalogEntry], id: &str) -> Result<&'a CatalogEntry, String> {
    catalog
        .iter()
        .find(|entry| entry.id.as_str() == id)
        .ok_or_else(|| {
            let ids = catalog
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!("`{id}` is not in the catalog. It has: {ids}")
        })
}

fn print_catalog(catalog: &[CatalogEntry]) {
    for entry in catalog {
        let state =
            entry
                .busy
                .as_deref()
                .or(entry.state.as_deref())
                .unwrap_or(if entry.installed {
                    "installed"
                } else {
                    "not installed"
                });
        let access = access_words(entry, "\t");
        let standing = match (&entry.replacement, entry.official) {
            // It has the id of an official or a listed extension, and Irori has no record that it
            // installed that one.
            (Some(new), _) if new.listed => "\tnot the reviewed one",
            (Some(_), _) => "\tnot confirmed official",
            (None, false) if entry.listed => "\tfrom another author",
            (None, false) if entry.taken_off => {
                "\ttaken off the list of extensions from other authors"
            }
            (None, false) => "\tnot official",
            (None, true) => "",
        };
        // For an installed one, this is about the version it could be updated to.
        let unavailable = entry.unavailable.as_ref().map_or_else(String::new, |why| {
            let what = if entry.installed {
                "no update"
            } else {
                "not available"
            };
            format!("\t{what}: {why}")
        });
        let reason = entry
            .reason
            .as_deref()
            .map(|reason| format!("\t{reason}"))
            .unwrap_or_default();
        println!(
            "{}\t{}\t{state}{standing}{access}{unavailable}{reason}",
            entry.id, entry.name
        );
    }
}

/// What `full_access` and `expose` say of an extension in a list, each after `gap`.
fn access_words(entry: &CatalogEntry, gap: &str) -> String {
    let words = [
        (entry.full_access, "full access"),
        (entry.expose, "reachable from the internet"),
    ];
    let words = words.iter().filter(|(has, _)| *has);
    words.map(|(_, what)| format!("{gap}{what}")).collect()
}

/// Who wrote it, its licence and where its source is, a line each. What the author left out is
/// said to be missing, not left out in turn.
fn origin_lines(origin: &Origin) -> [String; 3] {
    let given = |value: &Option<String>| value.clone().unwrap_or_else(|| "not given".to_owned());
    [
        format!("Author: {}", given(&origin.author)),
        format!("Licence: {}", given(&origin.license)),
        format!("Source: {}", given(&origin.source)),
    ]
}

/// What a person reads before installing a package by its address.
fn package_lines(package: &InspectedPackage) -> Vec<String> {
    let mut lines = vec![format!(
        "{} {} (`{}`)",
        package.name, package.version, package.id
    )];
    if let Some(official) = &package.official_name {
        lines.push(format!(
            "It has the id of the official {official} extension, but Irori cannot confirm that it \
             is that extension."
        ));
    }
    lines.extend(package.description.clone());
    lines.extend(origin_lines(&package.origin));
    lines.push(
        "The author, licence and source are the package's own words. Irori does not check them."
            .into(),
    );
    lines.extend(access_lines(&package.permissions));
    if package.full_access {
        lines.push(format!("It {FULL_ACCESS}"));
    }
    if package.permissions.expose {
        lines.push("It makes Irori reachable from the internet.".to_owned());
    }
    let open = WithoutSignIn {
        webhook: package.webhook,
        public_file: package.public_file.clone(),
    };
    lines.extend(open.in_words());
    lines
}

/// Everything a package asks for, and how far that can be relied on.
fn access_lines(permissions: &Permissions) -> Vec<String> {
    let asks = permissions.in_words();
    let mut lines = Vec::new();
    if asks.is_empty() {
        lines.push("It asks for no access beyond its own devices.".to_owned());
    } else {
        lines.push("It asks for access to:".to_owned());
        lines.extend(asks.into_iter().map(|line| format!("  - {line}")));
    }
    lines.push(
        "This is what the author declares. Irori does not limit the extension to it.".to_owned(),
    );
    lines
}

/// What an install by id puts in place.
struct Offer<'a> {
    name: &'a str,
    version: &'a str,
    /// On the list of extensions from other authors.
    listed: bool,
    origin: &'a Origin,
    permissions: Option<&'a Permissions>,
    without_sign_in: Option<&'a WithoutSignIn>,
    full_access: bool,
    expose: bool,
}

/// What installing `entry` puts in place, which an installed package with the same id may not be.
fn offer(entry: &CatalogEntry) -> Offer<'_> {
    match &entry.replacement {
        Some(new) => Offer {
            name: &new.name,
            version: &entry.version,
            listed: new.listed,
            origin: &new.origin,
            permissions: new.permissions.as_ref(),
            without_sign_in: new.without_sign_in.as_ref(),
            full_access: new.full_access,
            expose: new.expose,
        },
        None => Offer {
            name: &entry.name,
            version: &entry.version,
            listed: entry.listed,
            origin: &entry.origin,
            permissions: entry.permissions.as_ref(),
            without_sign_in: entry.without_sign_in.as_ref(),
            full_access: entry.full_access,
            expose: entry.expose,
        },
    }
}

impl Offer<'_> {
    fn needs_approval(&self) -> bool {
        self.full_access || self.expose
    }

    /// What a person reads before they say yes, or nothing for one that needs no yes.
    fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.listed {
            lines.push(format!(
                "{} {} is from another author.",
                self.name, self.version
            ));
            lines.extend(origin_lines(self.origin));
            lines
                .push("Irori's maintainers reviewed this version before it was listed.".to_owned());
            if let Some(permissions) = self.permissions {
                lines.extend(access_lines(permissions));
            }
            lines.extend(
                self.without_sign_in
                    .map(|o| o.in_words())
                    .unwrap_or_default(),
            );
        }
        if self.full_access {
            lines.push(format!("{} {FULL_ACCESS}", self.name));
        }
        if self.expose {
            lines.push(format!("{} {EXPOSE}", self.name));
        }
        lines
    }

    /// `Ok(true)` sends the install. `Ok(false)` means ask on a terminal. Without a terminal
    /// (`--json` included), a needed yes that wasn't given as a flag is an error. `--yes` is
    /// enough for one from another author, but does not approve full access or making Irori
    /// reachable from the internet.
    fn gate(&self, approve: bool, yes: bool, interactive: bool) -> Result<bool, String> {
        let flag = if self.needs_approval() {
            (!approve).then_some("--approve-full-access")
        } else {
            (self.listed && !approve && !yes).then_some("--yes")
        };
        match flag {
            None => Ok(true),
            Some(_) if interactive => Ok(false),
            Some(flag) => Err(format!(
                "{} was not installed. Re-run with {flag}.",
                self.name
            )),
        }
    }
}

/// Says what is about to be installed, and asks when that needs a yes. Returns whether to send
/// the install.
fn approve(offer: &Offer<'_>, flag: bool, yes: bool, json: bool) -> Result<bool, String> {
    let interactive = !json && std::io::IsTerminal::is_terminal(&std::io::stdin());
    for line in offer.lines() {
        eprintln!("{line}");
    }
    if offer.gate(flag, yes, interactive)? {
        return Ok(true);
    }
    prompt::confirm("Install it?", false, false)
}

/// Shows what the package says about itself, asks, and installs that package.
///
/// One that has full access, or makes Irori reachable from the internet, needs a yes to that:
/// on a terminal, or as the flag. For any other, a script isn't asked, as before.
async fn install_url(
    client: &Client,
    url: &str,
    flag: bool,
    yes: bool,
    json: bool,
) -> Result<(), String> {
    let package: InspectedPackage = client
        .post_slow("/api/extensions/inspect", &json!({ "url": url }))
        .await
        .map_err(|error| match error.status {
            // An Irori from before 1.10.0 has no such route.
            Some(404 | 405) => "that Irori is older than this command: update it to 1.10.0 \
                 or later, or run the `irori` that came with it"
                .to_owned(),
            _ => err(error),
        })?;
    for line in package_lines(&package) {
        eprintln!("{line}");
    }
    let interactive = !json && std::io::IsTerminal::is_terminal(&std::io::stdin());
    let asks_for_more = package.full_access || package.permissions.expose;
    let install = if flag || (!asks_for_more && (yes || !interactive)) {
        true
    } else if interactive {
        prompt::confirm("Install it?", false, false)?
    } else {
        return Err(format!(
            "`{}` was not installed: what it asks for needs approval. \
             Re-run with --approve-full-access.",
            package.id
        ));
    };
    if !install {
        return output::done(json, "did not install it");
    }
    let body = json!({
        "url": url,
        "approve_full_access": asks_for_more,
        "sha256": package.sha256,
    });
    client
        .empty_slow(
            reqwest::Method::POST,
            "/api/extensions/install",
            Some(&body),
        )
        .await
        .map_err(err)?;
    output::done(json, &format!("installed {}", package.id))
}

async fn uninstall(
    client: &Client,
    id: Option<String>,
    forget: bool,
    json: bool,
    yes: bool,
) -> Result<(), String> {
    let catalog = client
        .get::<Vec<CatalogEntry>>("/api/catalog")
        .await
        .map_err(err)?;
    let installed: Vec<&CatalogEntry> = catalog.iter().filter(|entry| entry.installed).collect();
    let id = match id {
        Some(id) => {
            if !installed.iter().any(|entry| entry.id.as_str() == id) {
                let ids = installed
                    .iter()
                    .map(|entry| entry.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let ids = if ids.is_empty() {
                    "none are installed".to_owned()
                } else {
                    format!("installed: {ids}")
                };
                return Err(format!("`{id}` is not installed. {ids}"));
            }
            id
        }
        None => {
            if installed.is_empty() {
                return output::done(json, "no extensions are installed");
            }
            if json {
                return Err("pass the extension id. --json does not open the menu.".to_owned());
            }
            let rows = installed
                .iter()
                .map(|entry| {
                    let state = entry.state.as_deref().unwrap_or("installed");
                    let access = access_words(entry, "    ");
                    format!("{:<10}  {:<12}  {state}{access}", entry.id, entry.name)
                })
                .collect::<Vec<_>>();
            let Some(index) = prompt::choose("Installed extensions:", &rows)? else {
                println!("left them installed");
                return Ok(());
            };
            installed[index].id.to_string()
        }
    };
    let entry = installed
        .iter()
        .find(|entry| entry.id.as_str() == id)
        .copied();
    let home: Home = client.get("/api/home").await.map_err(err)?;
    let devices = home
        .devices
        .iter()
        .filter(|device| device.protocol.as_str() == id)
        .count();
    let name = entry
        .map(|entry| entry.name.as_str())
        .unwrap_or(id.as_str());
    let kept = entry.map(|entry| entry.keeps.join(", "));
    let kept = match kept.filter(|kept| !kept.is_empty()) {
        Some(kept) if forget => format!(" Also deleted: {kept}."),
        Some(kept) => format!(" Kept for the next install: {kept}. --forget deletes it."),
        None => String::new(),
    };
    let question = format!(
        "Uninstall {name}? The package and any passwords, keys and codes you gave it are deleted, and \
         {devices} of its devices leave the home.{kept}"
    );
    if !prompt::confirm(&question, yes, json)? {
        return output::done(json, "left it installed");
    }
    client
        .empty(
            reqwest::Method::DELETE,
            &format!(
                "/api/extensions/{}{}",
                seg(&id)?,
                if forget { "?forget=true" } else { "" }
            ),
            None::<&()>,
        )
        .await
        .map_err(err)?;
    output::done(json, &format!("uninstalled {id}"))
}

async fn follow_log(client: &Client, id: &str, follow: bool, json: bool) -> Result<(), String> {
    let mut last: Option<String> = None;
    loop {
        let body = client
            .get::<irori_client::Lines>(&format!("/api/extensions/{}/log", seg(id)?))
            .await
            .map_err(err)?;
        let fresh = fresh_lines(&body.lines, last.as_deref());
        if json && !follow {
            return output::json_out(&body.lines);
        }
        for line in fresh {
            // Following has no last line to close one document on, so each line is its
            // own, as `watch` does with frames.
            if json {
                output::json_out(line)?;
            } else {
                println!("{line}");
            }
        }
        last = body.lines.last().cloned().or(last);
        if !follow {
            return Ok(());
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
        }
    }
}

fn fresh_lines<'a>(lines: &'a [String], last: Option<&str>) -> &'a [String] {
    let Some(last) = last else {
        return lines;
    };
    match lines.iter().rposition(|line| line == last) {
        Some(index) => &lines[index + 1..],
        None => lines,
    }
}

/// What was given on the command line, as the fields the API takes. `initial` is read as what
/// the kind holds: a toggle's is `true` or `false`, a number's a number.
fn helper_fields(kind: HelperKind, settings: HelperSettings) -> Result<Map<String, Value>, String> {
    let mut fields = Map::new();
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            fields.insert(key.to_owned(), value);
        }
    };
    put("min", settings.min.map(|n| json!(n)));
    put("max", settings.max.map(|n| json!(n)));
    // A timer's step is how long it runs.
    let step = if kind == HelperKind::Timer {
        "duration"
    } else {
        "step"
    };
    put(step, settings.step.map(|n| json!(n)));
    put("unit", settings.unit.map(|unit| json!(unit)));
    put("mode", settings.mode.map(|mode| json!(mode)));
    put(
        "options",
        (!settings.options.is_empty()).then(|| json!(settings.options)),
    );
    put("min_length", settings.min_length.map(|n| json!(n)));
    put("max_length", settings.max_length.map(|n| json!(n)));
    let initial = match (kind, settings.initial) {
        (_, None) => None,
        (HelperKind::Toggle, Some(text)) => Some(match text.as_str() {
            "true" | "on" => json!(true),
            "false" | "off" => json!(false),
            other => return Err(format!("a toggle starts `on` or `off`, not `{other}`")),
        }),
        (HelperKind::Number | HelperKind::Counter, Some(text)) => Some(json!(
            text.parse::<f64>()
                .map_err(|_| format!("`{text}` is not a number to start at"))?
        )),
        (_, Some(text)) => Some(json!(text)),
    };
    put("initial", initial);
    for setting in settings.set {
        let (key, value) = setting
            .split_once('=')
            .ok_or_else(|| format!("`--set {setting}` is not a setting: write it as key=value"))?;
        let value = value.trim();
        fields.insert(
            key.trim().to_owned(),
            serde_json::from_str(value).unwrap_or_else(|_| json!(value)),
        );
    }
    Ok(fields)
}

pub async fn helpers(remote: &Remote, cmd: HelpersCmd) -> Result<(), String> {
    let link = connect::connect(remote)?;
    let cmd = match cmd {
        HelpersCmd::Toggle { cmd } => cmd,
        HelpersCmd::List => {
            let helpers = link
                .client
                .get::<Vec<Value>>("/api/helpers")
                .await
                .map_err(err)?;
            return output::show(link.json, &helpers, || {
                for helper in &helpers {
                    let text = |key: &str| helper[key].as_str().unwrap_or("—");
                    println!(
                        "{}\t{}\t{}\t{}",
                        text("kind"),
                        text("id"),
                        text("entity_id"),
                        text("name")
                    );
                }
            });
        }
        HelpersCmd::Add {
            kind,
            name,
            settings,
        } => {
            let mut body = helper_fields(kind, settings)?;
            body.insert("name".into(), json!(name));
            let made = link
                .client
                .post::<Value>(&format!("/api/helpers/{}", kind.table()), &body)
                .await
                .map_err(err)?;
            return output::show(link.json, &made, || {
                println!(
                    "added {}",
                    made["entity_id"].as_str().unwrap_or(name.as_str())
                );
            });
        }
        HelpersCmd::Set {
            kind,
            id,
            name,
            settings,
        } => {
            let mut body = helper_fields(kind, settings)?;
            if let Some(name) = name {
                body.insert("name".into(), json!(name));
            }
            if body.is_empty() {
                return Err("nothing to change: give a setting, such as --max 80".into());
            }
            link.client
                .empty(
                    reqwest::Method::PATCH,
                    &format!("/api/helpers/{}/{}", kind.table(), seg(&id)?),
                    Some(&body),
                )
                .await
                .map_err(err)?;
            return output::done(link.json, &format!("changed {id}"));
        }
        HelpersCmd::Remove { kind, id } => {
            if !prompt::confirm(&format!("Remove the helper {id}?"), link.yes, link.json)? {
                return output::done(link.json, "left the helper");
            }
            link.client
                .empty(
                    reqwest::Method::DELETE,
                    &format!("/api/helpers/{}/{}", kind.table(), seg(&id)?),
                    None::<&()>,
                )
                .await
                .map_err(err)?;
            return output::done(link.json, &format!("removed {id}"));
        }
    };
    match cmd {
        ToggleCmd::Add { name } => {
            link.client
                .empty(
                    reqwest::Method::POST,
                    "/api/helpers/toggles",
                    Some(&json!({ "name": name })),
                )
                .await
                .map_err(err)?;
            output::done(link.json, &format!("added a toggle called {name}"))
        }
        ToggleCmd::Remove { id } => {
            if !prompt::confirm(&format!("Remove the toggle {id}?"), link.yes, link.json)? {
                return output::done(link.json, "left the toggle");
            }
            link.client
                .empty(
                    reqwest::Method::DELETE,
                    &format!("/api/helpers/toggles/{}", seg(&id)?),
                    None::<&()>,
                )
                .await
                .map_err(err)?;
            output::done(link.json, &format!("removed {id}"))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_package_by_address_says_what_its_author_left_out() {
        let mut package: InspectedPackage = serde_json::from_value(json!({
            "id": "lamp", "name": "Lamp", "version": "0.2.0", "author": "Sam Example",
            "full_access": false, "permissions": {}, "sha256": "00",
        }))
        .unwrap();
        let said = package_lines(&package).join("\n");
        assert!(said.contains("Author: Sam Example"), "{said}");
        assert!(said.contains("Licence: not given"), "{said}");
        assert!(!said.contains("official"), "{said}");
        assert!(said.contains("Source: not given"), "{said}");
        assert!(!said.contains("full access"), "{said}");
        assert!(!said.contains("without a sign-in"), "{said}");
        package.webhook = true;
        package.public_file = Some("com.example.key.pem".into());
        let said = package_lines(&package).join("\n");
        assert!(said.contains("without a sign-in"), "{said}");
        assert!(
            said.contains("/.well-known/appspecific/com.example.key.pem"),
            "{said}"
        );
        package.full_access = true;
        package.permissions.expose = true;
        let said = package_lines(&package).join("\n");
        assert!(said.contains("full access to this machine"), "{said}");
        assert!(said.contains("reachable from the internet"), "{said}");

        package.official_name = Some("MQTT".into());
        let said = package_lines(&package).join("\n");
        assert!(said.contains("the official MQTT extension, but"), "{said}");
    }

    /// Access that doesn't amount to full access is said too: a package that reads Irori's own
    /// folder reads the saved passwords.
    #[test]
    fn a_package_by_address_says_everything_it_asks_for() {
        assert!(Permissions::default().in_words().is_empty());
        let permissions: Permissions = serde_json::from_value(json!({
            "api": ["registry:read", "states:read", "events:read", "services:call", "history:read"],
            "lan": true,
            "bluetooth": true,
            "network": ["api.example.com"],
            "serial": ["/dev/ttyUSB0"],
            "host_fs": ["$CONFIG"],
        }))
        .unwrap();
        assert!(!permissions.full_access());
        let said = permissions.in_words().join("\n");
        for expected in [
            "saved passwords",
            "$CONFIG",
            "local network",
            "Bluetooth",
            "api.example.com",
            "/dev/ttyUSB0",
            "control of every device",
            "the history of every entity",
            "the current state of every entity",
            "every event",
            "the list of every device",
        ] {
            assert!(said.contains(expected), "{expected}: {said}");
        }
        for (path, passwords, history) in [
            ("$CONFIG/rules", false, false),
            ("$DATA", false, true),
            ("$CONFIG", true, false),
        ] {
            let permissions: Permissions =
                serde_json::from_value(json!({ "host_fs": [path] })).unwrap();
            let said = permissions.in_words().join("\n");
            assert_eq!(said.contains("saved passwords"), passwords, "{said}");
            assert_eq!(said.contains("history"), history, "{said}");
        }
    }

    fn entry(listed: bool, full_access: bool, expose: bool) -> CatalogEntry {
        serde_json::from_value(json!({
            "id": "example", "name": "Example", "category": "protocol", "description": "",
            "version": "0.1.0", "official": !listed, "listed": listed, "installed": false,
            "author": "Sam Example", "full_access": full_access, "expose": expose,
            "permissions": { "host_fs": ["$CONFIG"], "network": ["api.example.com"] },
            "without_sign_in": { "webhook": true, "public_file": "key.pem" },
        }))
        .unwrap()
    }

    #[test]
    fn json_without_the_flag_refuses_full_access() {
        for (full_access, expose) in [(true, false), (false, true), (true, true)] {
            for listed in [true, false] {
                let entry = entry(listed, full_access, expose);
                let offer = offer(&entry);
                // `--yes` alone is not that approval.
                let error = offer.gate(false, true, false).unwrap_err();
                assert!(error.contains("--approve-full-access"), "{error}");
                assert!(offer.gate(true, false, false).unwrap());
                assert!(!offer.gate(false, true, true).unwrap());
                let said = offer.lines().join("\n");
                assert_eq!(said.contains("full access to this machine"), full_access);
                assert_eq!(said.contains("reachable from the internet"), expose);
            }
        }
        assert!(
            offer(&entry(false, false, false))
                .gate(false, false, false)
                .unwrap()
        );
    }

    /// One from another author always needs a yes, with what the Extensions page says about it.
    #[test]
    fn one_from_another_author_is_always_asked_about() {
        let entry = entry(true, false, false);
        let offer = offer(&entry);
        assert!(!offer.gate(false, false, true).unwrap());
        let error = offer.gate(false, false, false).unwrap_err();
        assert!(error.contains("--yes"), "{error}");
        assert!(offer.gate(false, true, false).unwrap());
        let said = offer.lines().join("\n");
        for expected in [
            "from another author",
            "Author: Sam Example",
            "Licence: not given",
            "Source: not given",
            "saved passwords",
            "api.example.com",
            "reviewed this version",
            "does not limit",
            "without a sign-in",
            "/.well-known/appspecific/key.pem",
        ] {
            assert!(said.contains(expected), "{expected}: {said}");
        }
    }
}
