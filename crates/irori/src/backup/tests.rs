use super::*;

/// A config dir and a data dir with a real WAL database, a package, and some noise.
fn home() -> anyhow::Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir()?;
    let (config, data) = (tmp.path().join("config"), tmp.path().join("data"));
    fs::create_dir_all(config.join("flows"))?;
    fs::create_dir_all(config.join(".git"))?;
    fs::write(config.join(".git/HEAD"), "ref: refs/heads/main")?;
    fs::write(config.join("areas.toml"), "[areas.hall]\nname = \"Hall\"\n")?;
    fs::write(config.join("flows/a.json"), "{}")?;
    let db = crate::db::open(&data)?;
    let conn = Connection::open(&db.path)?;
    conn.execute_batch(
        "CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (42);
         INSERT INTO state_history (entity_id, updated_ns, state) VALUES ('a', 1, 'then');",
    )?;
    // Left open on purpose: the snapshot has to work with a live writer.
    std::mem::forget(conn);
    fs::create_dir_all(data.join("extension-data/zigbee"))?;
    fs::write(data.join("extension-data/zigbee/key"), "network-key")?;
    fs::create_dir_all(data.join("extensions/demo"))?;
    fs::write(data.join("extensions/demo/bin"), "big")?;
    fs::create_dir_all(data.join("ollama"))?;
    fs::write(data.join("ollama/model"), "huge")?;
    fs::write(data.join("cli.url"), "http://127.0.0.1:1")?;
    Ok(tmp)
}

fn paths(tmp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    (tmp.path().join("config"), tmp.path().join("data"))
}

fn names(archive: &Path, key: Option<&str>) -> anyhow::Result<Vec<String>> {
    let mut ar = tar::Archive::new(GzDecoder::new(open_stream(archive, key)?));
    let mut out = Vec::new();
    for entry in ar.entries()? {
        out.push(
            entry?
                .path()?
                .to_string_lossy()
                .trim_start_matches("./")
                .to_owned(),
        );
    }
    Ok(out)
}

fn sql(data: &Path, q: &str) -> anyhow::Result<String> {
    let conn = Connection::open(data.join("irori.db"))?;
    Ok(conn.query_row(q, [], |r| r.get::<_, i64>(0))?.to_string())
}

fn restore_now(
    archive: &Path,
    key: Option<&str>,
    parts: Parts,
    config: &Path,
    data: &Path,
) -> anyhow::Result<Restored> {
    stage(archive, key, parts, data)?;
    let done = apply_pending(config, data).context("nothing was staged")?;
    ensure!(done.ok, "the restore failed: {:?}", done.error);
    Ok(done)
}

#[test]
fn a_backup_holds_state_and_leaves_out_what_is_rebuilt_or_not_ours() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let out = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    assert_eq!(fs::metadata(&out)?.permissions().mode() & 0o777, 0o600);
    let all = names(&out, None)?;
    for want in [
        "manifest.json",
        "config/areas.toml",
        "config/flows/a.json",
        "data/irori.db",
        "data/extension-data/zigbee/key",
    ] {
        assert!(all.iter().any(|n| n == want), "{want} in {all:?}");
    }
    for not in [
        "ollama",
        "cli.url",
        "data/extensions",
        "backups",
        "-wal",
        "-shm",
        ".staging",
        ".git",
    ] {
        assert!(!all.iter().any(|n| n.contains(not)), "{not} in {all:?}");
    }
    assert_eq!(all[0], "manifest.json");
    let (sealed, manifest) = inspect(&out)?;
    assert!(!sealed);
    assert_eq!(manifest.extensions, ["demo"]);
    assert_eq!(list(&dir(&data)).len(), 1);
    Ok(())
}

#[test]
fn history_can_be_left_out_to_make_a_smaller_backup() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let out = create(
        &config,
        &data,
        &dir(&data),
        Plan {
            key: None,
            include_history: false,
        },
    )?;
    assert!(!inspect(&out)?.1.history);
    let fresh = tempfile::tempdir()?;
    let (c2, d2) = (fresh.path().join("c"), fresh.path().join("d"));
    restore_now(&out, None, Parts::ALL, &c2, &d2)?;
    assert_eq!(sql(&d2, "SELECT n FROM t")?, "42");
    assert_eq!(sql(&d2, "SELECT count(*) FROM state_history")?, "0");
    Ok(())
}

#[test]
fn a_sealed_backup_needs_its_key_and_says_so_without_it() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let key = crypt::generate_key();
    let out = create(
        &config,
        &data,
        &dir(&data),
        Plan {
            key: Some(&key),
            include_history: true,
        },
    )?;
    assert!(out.to_string_lossy().ends_with(".tar.gz.enc"));
    // Listing needs no key; the file shows nothing of the home.
    let (sealed, manifest) = inspect(&out)?;
    assert!(sealed && manifest.encrypted);
    let bytes = fs::read(&out)?;
    for secret in ["areas.toml", "network-key", "SQLite format"] {
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "{secret} is readable"
        );
    }
    let no_key = stage(&out, None, Parts::ALL, &data).expect_err("refused");
    assert!(no_key.downcast_ref::<NeedsKey>().is_some(), "{no_key:#}");
    let wrong = stage(&out, Some("not-it"), Parts::ALL, &data).expect_err("refused");
    assert!(format!("{wrong:#}").contains("wrong key"), "{wrong:#}");
    assert!(!pending(&data), "a refused restore leaves nothing staged");
    // The key, typed loosely, opens it, and the home comes back.
    fs::remove_file(config.join("areas.toml"))?;
    let loose = key.to_lowercase().replace('-', " ");
    let done = restore_now(&out, Some(&loose), Parts::ALL, &config, &data)?;
    assert!(done.ok, "{done:?}");
    assert!(config.join("areas.toml").exists());
    Ok(())
}

#[test]
fn restore_brings_back_what_was_lost_and_keeps_the_home_it_replaced() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    fs::remove_file(config.join("areas.toml"))?;
    fs::write(config.join("extra.toml"), "")?;
    fs::remove_dir_all(data.join("extension-data"))?;
    fs::remove_file(data.join("irori.db"))?;
    let _ = fs::remove_file(data.join("irori.db-wal"));
    let _ = fs::remove_file(data.join("irori.db-shm"));

    let done = restore_now(&backup, None, Parts::ALL, &config, &data)?;
    assert!(done.ok, "{done:?}");
    assert!(config.join("areas.toml").exists());
    assert!(
        !config.join("extra.toml").exists(),
        "a file the backup lacks is gone"
    );
    assert_eq!(
        fs::read_to_string(config.join(".git/HEAD"))?,
        "ref: refs/heads/main",
        "the git history is theirs"
    );
    assert_eq!(
        fs::read_to_string(data.join("extension-data/zigbee/key"))?,
        "network-key"
    );
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    // Packages and models weren't touched.
    assert!(data.join("extensions/demo/bin").exists());
    assert!(data.join("ollama/model").exists());
    let safety = done.safety_copy.expect("there was a home to keep");
    assert!(safety.starts_with(SAFETY_PREFIX) && dir(&data).join(&safety).exists());
    assert!(!pending(&data) && last_restore(&data).is_some_and(|r| r.ok));
    Ok(())
}

#[test]
fn restore_onto_a_new_machine_needs_no_safety_copy() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let fresh = tempfile::tempdir()?;
    let (c2, d2) = (fresh.path().join("c"), fresh.path().join("d"));
    let done = restore_now(&backup, None, Parts::ALL, &c2, &d2)?;
    assert!(done.safety_copy.is_none());
    assert!(c2.join("flows/a.json").exists() && d2.join("irori.db").exists());
    Ok(())
}

#[test]
fn everything_but_the_history_can_be_restored_keeping_the_history_there_is() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    // Since the backup: the home moved on.
    {
        let conn = Connection::open(data.join("irori.db"))?;
        conn.execute_batch("UPDATE t SET n = 7; INSERT INTO state_history (entity_id, updated_ns, state) VALUES ('a', 2, 'now');")?;
    }
    fs::write(config.join("areas.toml"), "# changed")?;
    let parts = Parts {
        history: false,
        ..Parts::ALL
    };
    restore_now(&backup, None, parts, &config, &data)?;
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42", "state came back");
    assert_eq!(
        sql(&data, "SELECT count(*) FROM state_history")?,
        "2",
        "history stayed"
    );
    assert!(fs::read_to_string(config.join("areas.toml"))?.contains("Hall"));

    // And the other way: only the settings.
    fs::write(config.join("areas.toml"), "# changed again")?;
    let only_settings = Parts {
        settings: true,
        extensions: false,
        state: false,
        history: false,
        activity: false,
    };
    restore_now(&backup, None, only_settings, &config, &data)?;
    assert!(fs::read_to_string(config.join("areas.toml"))?.contains("Hall"));
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    Ok(())
}

/// Now, as the log counts it. A row older than the days it is kept is pruned as the log opens.
fn now() -> i64 {
    i64::try_from(jiff::Timestamp::now().as_nanosecond()).unwrap_or(i64::MAX)
}

/// The activity log is the record of who changed the home, so a restore is not a way to take the
/// last month out of it: it stays as it is unless it is asked for (`docs/specs/access.md` §3).
#[test]
fn the_activity_log_stays_as_it_is_unless_a_restore_asks_for_it() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    // The log, with one row in it, then a backup, then a row more.
    drop(crate::audit::Audit::open(
        &data.join("irori.db"),
        crate::audit::Keep::default(),
    )?);
    let row = |what: &str| -> anyhow::Result<()> {
        Connection::open(data.join("irori.db"))?.execute(
            "INSERT INTO audit (at_ns, actor_kind, action, outcome) VALUES (?1, 'irori', ?2, 'ok')",
            rusqlite::params![now(), what],
        )?;
        Ok(())
    };
    row("then")?;
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    assert!(inspect(&backup)?.1.activity);
    row("since")?;
    let rows = |data: &Path| sql(data, "SELECT count(*) FROM audit");

    // The usual restore: the state goes back, the log is left alone.
    Connection::open(data.join("irori.db"))?.execute_batch("UPDATE t SET n = 7")?;
    restore_now(&backup, None, Parts::USUAL, &config, &data)?;
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    assert_eq!(rows(&data)?, "2", "the row since the backup is still there");

    // Only the settings: the same.
    restore_now(
        &backup,
        None,
        Parts {
            settings: true,
            extensions: false,
            state: false,
            history: false,
            activity: false,
        },
        &config,
        &data,
    )?;
    assert_eq!(rows(&data)?, "2");

    // Asked for, and only that: the log is the backup's and nothing else moves.
    Connection::open(data.join("irori.db"))?.execute_batch("UPDATE t SET n = 9")?;
    restore_now(
        &backup,
        None,
        Parts {
            settings: false,
            extensions: false,
            state: false,
            history: false,
            activity: true,
        },
        &config,
        &data,
    )?;
    assert_eq!(rows(&data)?, "1", "the log as the backup had it");
    assert_eq!(
        sql(&data, "SELECT n FROM t")?,
        "9",
        "and the state is not touched"
    );

    // Everything, on a machine that has nothing: the log comes with it.
    let fresh = tempfile::tempdir()?;
    let (c2, d2) = (fresh.path().join("c"), fresh.path().join("d"));
    restore_now(&backup, None, Parts::ALL, &c2, &d2)?;
    assert_eq!(rows(&d2)?, "1");
    Ok(())
}

/// After the restart that applies a restore, the log says so once, as Irori itself, and says
/// whether the log was brought back or left.
#[tokio::test]
async fn a_restore_is_written_down_once_after_it_is_applied() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    restore_now(&backup, None, Parts::USUAL, &config, &data)?;
    let audit = crate::audit::Audit::open(&data.join("irori.db"), crate::audit::Keep::default())?;
    record_restore(&audit, &data);
    record_restore(&audit, &data);
    let mut rows = Vec::new();
    for _ in 0..200 {
        rows = audit
            .list(&crate::audit::Query {
                action: Some("restore_applied".to_owned()),
                ..Default::default()
            })
            .map_err(anyhow::Error::msg)?
            .entries;
        if !rows.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rows.len(), 1, "once: {rows:?}");
    assert_eq!(rows[0].actor.to_string(), "Irori");
    let said = rows[0].detail.clone().unwrap_or_default();
    assert!(
        said.contains("settings") && said.contains("left as it was"),
        "{said}"
    );
    assert!(last_restore(&data).is_some_and(|r| r.audited));
    Ok(())
}

/// A backup from before the log existed has no table for it. Restoring the state from one must
/// not take the home's own log with it.
#[test]
fn a_backup_from_before_the_log_leaves_the_log_there_is() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    // The backup has the table (this version makes it in every backup), so take it out of the
    // archive's database the way an older version would have left it.
    let staged = tempfile::tempdir()?;
    let tree = staged.path().join("tree");
    fs::create_dir_all(&tree)?;
    unpack(&backup, None, &tree, room_at(&data))?;
    let old = tree.join("data/irori.db");
    Connection::open(&old)?.execute_batch("DROP TABLE IF EXISTS audit")?;
    drop(crate::audit::Audit::open(
        &data.join("irori.db"),
        crate::audit::Keep::default(),
    )?);
    Connection::open(data.join("irori.db"))?.execute(
        "INSERT INTO audit (at_ns, actor_kind, action, outcome) VALUES (?1, 'irori', 'kept', 'ok')",
        [now()],
    )?;
    compose_database(&data.join("irori.db"), &old, Parts::USUAL)?;
    assert_eq!(sql(&data, "SELECT count(*) FROM audit")?, "1");
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    Ok(())
}

/// The same when everything is asked for, the log included: a backup with nothing to give it
/// leaves the log as it is, and does not empty it.
#[test]
fn a_backup_from_before_the_log_leaves_it_there_even_when_everything_is_asked_for()
-> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let staged = tempfile::tempdir()?;
    let tree = staged.path().join("tree");
    fs::create_dir_all(&tree)?;
    unpack(&backup, None, &tree, room_at(&data))?;
    let old = tree.join("data/irori.db");
    Connection::open(&old)?.execute_batch("DROP TABLE IF EXISTS audit")?;
    drop(crate::audit::Audit::open(
        &data.join("irori.db"),
        crate::audit::Keep::default(),
    )?);
    Connection::open(data.join("irori.db"))?.execute(
        "INSERT INTO audit (at_ns, actor_kind, action, outcome) VALUES (?1, 'irori', 'kept', 'ok')",
        [now()],
    )?;
    compose_database(&data.join("irori.db"), &old, Parts::ALL)?;
    assert_eq!(sql(&data, "SELECT count(*) FROM audit")?, "1");
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    Ok(())
}

#[test]
fn a_home_with_a_config_problem_is_still_backed_up_and_restored() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    fs::write(config.join("floorplan.toml"), "this is = not [valid")?;
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let done = restore_now(&backup, None, Parts::ALL, &config, &data)?;
    assert!(
        done.ok && done.warnings.iter().any(|w| w.contains("floorplan.toml")),
        "{done:?}"
    );
    Ok(())
}

/// A member to put in a forged archive: name, kind, content, and a link target.
type Member<'a> = (&'a str, tar::EntryType, &'a [u8], Option<&'a str>);

/// A tarball by hand: the member kinds and names `tar` itself refuses to make.
fn forged(
    entries: &[(&str, tar::EntryType, &[u8], Option<&str>)],
    manifest_version: &str,
) -> anyhow::Result<PathBuf> {
    let dir = tempfile::tempdir()?.keep();
    let path = dir.join("irori-backup-forged.tar.gz");
    let mut tar = tar::Builder::new(GzEncoder::new(
        fs::File::create(&path)?,
        Compression::fast(),
    ));
    let manifest = serde_json::to_vec(&Manifest {
        format: FORMAT,
        irori_version: manifest_version.to_owned(),
        created_at: "2026-01-01T00:00:00Z".into(),
        extensions: vec![],
        extension_versions: Default::default(),
        encrypted: false,
        history: true,
        activity: true,
    })?;
    let mut all: Vec<Member> = vec![("manifest.json", tar::EntryType::Regular, &manifest, None)];
    all.extend_from_slice(entries);
    for (name, kind, data, link) in all {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        // `set_path` would refuse `..`; the point is to write it anyway.
        let raw = header.as_old_mut();
        raw.name[..name.len()].copy_from_slice(name.as_bytes());
        if let Some(link) = link {
            raw.linkname[..link.len()].copy_from_slice(link.as_bytes());
        }
        header.set_cksum();
        tar.append(&header, data)?;
    }
    tar.into_inner()?.finish()?;
    Ok(path)
}

#[test]
fn an_archive_that_could_escape_or_isnt_ours_is_refused_and_touches_nothing() -> anyhow::Result<()>
{
    use tar::EntryType::{Link, Regular, Symlink};
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let cases: [(&str, Vec<Member>); 6] = [
        ("outside the roots", vec![("evil", Regular, b"x", None)]),
        ("going up", vec![("config/../../evil", Regular, b"x", None)]),
        ("absolute", vec![("/etc/evil", Regular, b"x", None)]),
        (
            "a symlink",
            vec![("config/link", Symlink, b"", Some("/etc/passwd"))],
        ),
        (
            "a hardlink",
            vec![("config/hard", Link, b"", Some("/etc/passwd"))],
        ),
        (
            "twice",
            vec![
                ("config/a", Regular, b"1", None),
                ("config/a", Regular, b"2", None),
            ],
        ),
    ];
    for (what, entries) in cases {
        let bad = forged(&entries, "0.0.0")?;
        let err = stage(&bad, None, Parts::ALL, &data).expect_err(what);
        assert!(!pending(&data), "{what}: {err:#}");
    }
    assert!(config.join("areas.toml").exists());
    assert!(!tmp.path().join("evil").exists());
    Ok(())
}

#[test]
fn an_archive_cannot_unpack_to_more_than_there_is_room_for() -> anyhow::Result<()> {
    let bomb = forged(
        &[(
            "data/big",
            tar::EntryType::Regular,
            &vec![0_u8; 1 << 20],
            None,
        )],
        "0.0.0",
    )?;
    let into = tempfile::tempdir()?;
    let err = unpack(&bomb, None, into.path(), 64 * 1024).expect_err("refused");
    assert!(format!("{err:#}").contains("room"), "{err:#}");
    // And with room it is fine.
    let into = tempfile::tempdir()?;
    unpack(&bomb, None, into.path(), 4 << 20)?;
    Ok(())
}

#[test]
fn a_backup_from_a_newer_irori_is_refused() -> anyhow::Result<()> {
    let tmp = home()?;
    let (_, data) = paths(&tmp);
    let newer = forged(&[], "999.0.0")?;
    let result = stage(&newer, None, Parts::ALL, &data);
    // A development build (0.0.0) reads anything; a release refuses.
    assert_eq!(result.is_err(), crate::build_info::VERSION != "0.0.0");
    assert!(!newer_than_us("garbage"));
    Ok(())
}

#[test]
fn retention_keeps_the_newest_by_count_and_by_age_but_never_the_last_one() {
    let now: jiff::Timestamp = "2026-03-10T00:00:00Z".parse().expect("time");
    let day = |d: i64| (now.as_second() - d * 86_400).to_string();
    let _ = day;
    let at = |d: i64| jiff::Timestamp::from_second(now.as_second() - d * 86_400).expect("time");
    let entries: Vec<(String, jiff::Timestamp)> = vec![
        ("irori-backup-5.tar.gz".into(), at(1)),
        ("irori-backup-4.tar.gz".into(), at(2)),
        ("pre-restore-1.tar.gz".into(), at(3)),
        ("irori-backup-3.tar.gz".into(), at(40)),
        ("irori-backup-2.tar.gz".into(), at(50)),
    ];
    assert_eq!(
        expired(&entries, PREFIX, 3, None, now),
        ["irori-backup-2.tar.gz"].map(String::from)
    );
    assert_eq!(
        expired(&entries, PREFIX, 10, Some(30), now),
        ["irori-backup-3.tar.gz", "irori-backup-2.tar.gz"].map(String::from)
    );
    // Everything is old, and one is still kept.
    let old = vec![("irori-backup-1.tar.gz".to_owned(), at(400))];
    assert!(expired(&old, PREFIX, 1, Some(30), now).is_empty());
}

#[test]
fn only_our_own_names_may_be_asked_for() {
    assert!(is_backup_name("irori-backup-20260101-000000.tar.gz"));
    assert!(is_backup_name("irori-backup-20260101-000000.tar.gz.enc"));
    assert!(is_backup_name("pre-restore-20260101-000000.tar.gz"));
    for bad in [
        "../irori-backup-x.tar.gz",
        "irori-backup-../../x.tar.gz",
        "secrets.toml",
        "irori-backup-a/b.tar.gz",
        "irori-backup-x.zip",
    ] {
        assert!(!is_backup_name(bad), "{bad}");
    }
}

#[test]
fn a_restore_that_fails_half_way_puts_the_home_back_as_it_was() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    // The home moves on after the backup was taken.
    fs::write(
        config.join("areas.toml"),
        "[areas.hall]\nname = \"Changed\"\n",
    )?;
    let parts = Parts {
        settings: true,
        extensions: false,
        state: true,
        history: false,
        activity: false,
    };
    stage(&backup, None, parts, &data)?;
    // Damaged after it was checked: the settings go in, then the database can't be read.
    fs::write(
        data.join(PENDING).join("tree/data/irori.db"),
        b"not a database",
    )?;

    let done = apply_pending(&config, &data).context("nothing was staged")?;
    assert!(!done.ok);
    let error = done.error.expect("says why");
    assert!(error.contains("put back as it was"), "{error}");
    assert!(
        fs::read_to_string(config.join("areas.toml"))?.contains("Changed"),
        "the settings are the ones the home had, not the backup's"
    );
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    assert!(!data.join("restore-rollback").exists());
    Ok(())
}

#[test]
fn restoring_settings_that_open_the_network_says_so_first() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    fs::write(
        config.join("irori.toml"),
        "[server]\nallow_unauthenticated_lan = true\n",
    )?;
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let verified = stage(&backup, None, Parts::ALL, &data)?;
    assert!(
        verified
            .warnings
            .iter()
            .any(|w| w.contains("allow_unauthenticated_lan")),
        "{:?}",
        verified.warnings
    );
    Ok(())
}

#[test]
fn the_last_three_safety_copies_are_kept() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    for _ in 0..5 {
        restore_now(&backup, None, Parts::ALL, &config, &data)?;
    }
    let kept = fs::read_dir(dir(&data))?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(SAFETY_PREFIX))
        .count();
    assert_eq!(kept, 3);
    Ok(())
}

fn version(db: &Path) -> anyhow::Result<u32> {
    crate::db::version_of(db)
}

fn set_version(db: &Path, version: u32) -> anyhow::Result<()> {
    Connection::open(db)?.pragma_update(None, "user_version", version)?;
    Ok(())
}

/// Makes the file one from before versions: without what the versions since have added, which an
/// old file never had.
fn from_before_versions(db: &Path) -> anyhow::Result<()> {
    Connection::open(db)?.execute_batch(
        "ALTER TABLE statistic_entities DROP COLUMN available;
         DROP TABLE recorder_runs;
         DROP TABLE automation_calls;",
    )?;
    set_version(db, 0)
}

/// A backup keeps the database's version, and a restore of it leaves the home at the version
/// this build writes: otherwise a migration would run a second time on a file that had it.
#[test]
fn a_backup_and_its_restore_keep_the_database_version() -> anyhow::Result<()> {
    use crate::db::migrations::LATEST;
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let tree = tempfile::tempdir()?;
    unpack(&backup, None, tree.path(), room_at(&data))?;
    assert_eq!(version(&tree.path().join("data/irori.db"))?, LATEST);
    for parts in [Parts::ALL, Parts::USUAL] {
        restore_now(&backup, None, parts, &config, &data)?;
        assert_eq!(version(&data.join("irori.db"))?, LATEST, "{parts:?}");
        assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    }
    Ok(())
}

/// A backup whose database a newer Irori wrote is refused before anything is staged, a
/// development build included.
#[test]
fn a_backup_with_a_newer_database_is_refused() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let tree = tempfile::tempdir()?;
    let manifest = unpack(&backup, None, tree.path(), room_at(&data))?;
    checked(&manifest, tree.path())?;
    set_version(
        &tree.path().join("data/irori.db"),
        crate::db::migrations::LATEST + 1,
    )?;
    let error = format!(
        "{:#}",
        checked(&manifest, tree.path()).expect_err("refused")
    );
    assert!(error.contains("update Irori first"), "{error}");
    Ok(())
}

/// A backup from before versions is brought up to date before its tables are mixed with the
/// home's, and keeps its rows.
#[test]
fn a_backup_from_before_versions_is_brought_up_to_date() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let tree = tempfile::tempdir()?;
    unpack(&backup, None, tree.path(), room_at(&data))?;
    let old = tree.path().join("data/irori.db");
    from_before_versions(&old)?;
    Connection::open(&old)?.execute_batch("UPDATE t SET n = 7")?;
    compose_database(&data.join("irori.db"), &old, Parts::USUAL)?;
    assert_eq!(
        version(&data.join("irori.db"))?,
        crate::db::migrations::LATEST
    );
    assert_eq!(sql(&data, "SELECT n FROM t")?, "7");
    assert_eq!(sql(&data, "SELECT count(*) FROM state_history")?, "1");
    Ok(())
}

/// After going back to an older Irori, the home's file is newer than it and Irori won't start
/// on it; restoring the backup made before the update is the way back. The home's own history
/// and log can't be mixed into a file this build reads, so the backup is taken whole, and the
/// safety copy keeps the newer home.
#[test]
fn restoring_after_going_back_to_an_older_irori_takes_the_backup_whole() -> anyhow::Result<()> {
    use crate::db::migrations::LATEST;
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let db = data.join("irori.db");
    // The newer Irori moved on: new rows, and a version this build doesn't know.
    Connection::open(&db)?.execute_batch(
        "UPDATE t SET n = 9; INSERT INTO state_history (entity_id, updated_ns, state) \
         VALUES ('b', 2, 'newer')",
    )?;
    set_version(&db, LATEST + 1)?;
    assert!(
        crate::db::open(&data).is_err(),
        "Irori will not start on it"
    );

    let done = restore_now(&backup, None, Parts::USUAL, &config, &data)?;
    assert!(
        done.warnings.iter().any(|w| w.contains("put back whole")),
        "the owner is told the parts were not kept to: {:?}",
        done.warnings
    );
    assert_eq!(version(&db)?, LATEST);
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    assert_eq!(sql(&data, "SELECT count(*) FROM state_history")?, "1");
    crate::db::open(&data)?;

    let safety = dir(&data).join(done.safety_copy.expect("a safety copy"));
    let kept = tempfile::tempdir()?;
    unpack(&safety, None, kept.path(), room_at(&data))?;
    let kept = kept.path().join("data/irori.db");
    assert_eq!(
        version(&kept)?,
        LATEST + 1,
        "the safety copy is the newer home"
    );
    Ok(())
}

/// A restore that fails half way onto a newer home puts that home back as it was, newer file and
/// all.
#[test]
fn a_failed_restore_onto_a_newer_home_puts_it_back() -> anyhow::Result<()> {
    use crate::db::migrations::LATEST;
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let db = data.join("irori.db");
    Connection::open(&db)?.execute_batch("UPDATE t SET n = 9")?;
    set_version(&db, LATEST + 1)?;
    stage(&backup, None, Parts::USUAL, &data)?;
    fs::write(
        data.join(PENDING).join("tree/data/irori.db"),
        b"not a database",
    )?;
    let done = apply_pending(&config, &data).context("nothing was staged")?;
    assert!(!done.ok);
    let error = done.error.expect("says why");
    assert!(error.contains("put back as it was"), "{error}");
    assert!(
        !done.warnings.iter().any(|w| w.contains("put back whole")),
        "nothing was put back, so the note is not there: {:?}",
        done.warnings
    );
    assert_eq!(version(&db)?, LATEST + 1);
    assert_eq!(sql(&data, "SELECT n FROM t")?, "9");
    Ok(())
}

/// A home's file older than this build is read from a copy brought up to date: the file itself
/// is only replaced once the new one is whole, and the copy is gone afterwards.
#[test]
fn an_older_home_is_brought_up_to_date_in_a_copy() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let backup = create(&config, &data, &dir(&data), Plan::PLAIN)?;
    let tree = tempfile::tempdir()?;
    unpack(&backup, None, tree.path(), room_at(&data))?;
    let db = data.join("irori.db");
    Connection::open(&db)?.execute_batch(
        "INSERT INTO state_history (entity_id, updated_ns, state) VALUES ('b', 2, 'kept')",
    )?;
    from_before_versions(&db)?;
    // The home's own history stays, so it has to come through the copy.
    let keep_history = Parts {
        history: false,
        ..Parts::USUAL
    };
    compose_database(&db, &tree.path().join("data/irori.db"), keep_history)?;
    assert_eq!(version(&db)?, crate::db::migrations::LATEST);
    assert_eq!(sql(&data, "SELECT count(*) FROM state_history")?, "2");
    assert_eq!(sql(&data, "SELECT n FROM t")?, "42");
    let left: Vec<_> = fs::read_dir(&data)?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".restore-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    Ok(())
}

/// A backup never holds packages, models, the CLI's pointer or a setup code, so a restore doesn't
/// take them from one either: a crafted archive could otherwise replace an installed extension's
/// binary, point the CLI at another server, or plant a setup code its maker knows.
#[test]
fn a_restore_takes_nothing_a_backup_never_writes() -> anyhow::Result<()> {
    let tmp = home()?;
    let (config, data) = paths(&tmp);
    let tree = tmp.path().join("crafted");
    fs::create_dir_all(tree.join("data/extensions/demo"))?;
    fs::write(tree.join("data/extensions/demo/bin"), "planted")?;
    fs::create_dir_all(tree.join("data/ollama"))?;
    fs::write(tree.join("data/ollama/model"), "planted")?;
    // In capitals: on a disk that ignores case they would land on the real names.
    fs::write(tree.join("data/CLI.URL"), "http://elsewhere:1")?;
    fs::write(tree.join("data/Setup.Code"), "AAAA-AAAA-AAAA")?;
    fs::create_dir_all(tree.join("data/extension-data/zigbee"))?;
    fs::write(tree.join("data/extension-data/zigbee/key"), "restored")?;
    let parts = Parts {
        settings: false,
        extensions: true,
        state: false,
        history: false,
        activity: false,
    };
    put_back(&tree, &config, &data, parts)?;
    assert_eq!(fs::read_to_string(data.join("extensions/demo/bin"))?, "big");
    assert_eq!(fs::read_to_string(data.join("ollama/model"))?, "huge");
    assert_eq!(
        fs::read_to_string(data.join("cli.url"))?,
        "http://127.0.0.1:1"
    );
    // By the names in the folder, not by asking for them: a disk that ignores case would say
    // `CLI.URL` is there when it means `cli.url`.
    let names = fs::read_dir(&data)?
        .map(|item| Ok(item?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    for planted in ["setup.code", "Setup.Code", "CLI.URL"] {
        assert!(
            !names.iter().any(|name| name == planted),
            "{planted} in {names:?}"
        );
    }
    // What a backup does hold still comes back.
    assert_eq!(
        fs::read_to_string(data.join("extension-data/zigbee/key"))?,
        "restored"
    );
    Ok(())
}

#[test]
fn an_extension_that_comes_back_older_is_reported() -> anyhow::Result<()> {
    let packages = tempfile::tempdir()?;
    let demo = packages.path().join("demo");
    fs::create_dir(&demo)?;
    let manifest = include_str!("../../../../extensions/demo/irori-extension.toml");
    fs::write(demo.join("irori-extension.toml"), manifest)?;
    let now = crate::packages::installed_version(packages.path(), "demo").expect("its version");
    assert_eq!(
        crate::packages::installed_version(packages.path(), "mqtt"),
        None
    );

    let mut backup: Manifest = serde_json::from_value(serde_json::json!({
        "format": FORMAT, "irori_version": "1.9.0", "created_at": "2026-01-01T00:00:00Z",
        "extensions": ["demo"], "encrypted": false, "history": true,
    }))?;
    let said = |backup: &Manifest| older_than_before(backup, "demo", Some(now.clone()));
    assert_eq!(
        said(&backup),
        None,
        "a backup from before versions were recorded"
    );
    let mut had = |version: &str| {
        let version = Version::try_from(version).expect("a version");
        backup.extension_versions.insert("demo".into(), version);
        said(&backup)
    };
    assert_eq!(had(now.as_str()), None);
    assert_eq!(had("0.0.1"), None);
    assert!(had("999.0.0").is_some_and(|said| said.contains("999.0.0")));
    Ok(())
}
