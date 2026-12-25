use super::*;

/// A user of its own below the temporary folder, removed afterwards.
struct Sandbox {
    root: PathBuf,
    paths: Paths,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("vexel-backup-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(home.join("Dokumente")).unwrap();
        fs::create_dir_all(root.join("drive")).unwrap();
        let paths = Paths {
            config: home.join(".config/vexel/backup.toml"),
            key: home.join(".config/vexel/backup.key"),
            state: home.join(".local/state/vexel/backup.json"),
            lock: root.join("run/lock"),
            progress: root.join("run/progress"),
            mount: root.join("run/mount"),
            home,
        };
        Self { root, paths }
    }

    fn drive(&self) -> PathBuf {
        self.root.join("drive")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn targets_are_folders_or_ssh() {
    let repo = |text: &str| Target::parse(text).map(|t| t.repository());
    assert_eq!(repo(" /mnt/usb ").unwrap(), "/mnt/usb/vexel-backup");
    assert_eq!(
        repo("ml@nas:/backup/").unwrap(),
        "sftp:ml@nas:/backup/vexel-backup"
    );
    assert_eq!(repo("nas:").unwrap(), "sftp:nas:vexel-backup");
    for root in ["nas:/", "nas:////"] {
        assert_eq!(repo(root).unwrap(), "sftp:nas:/vexel-backup");
        assert_eq!(Target::parse(root).unwrap().to_string(), "nas:/");
    }
    for bad in [
        "",
        "nas",
        "relativ/pfad",
        "-oProxyCommand=x:/",
        ":/x",
        "a b:/x",
    ] {
        assert!(repo(bad).is_err(), "{bad}");
    }
}

#[test]
fn links_cannot_make_a_backup_include_itself() {
    use std::os::unix::fs::symlink;
    let sandbox = Sandbox::new("links");
    let paths = &sandbox.paths;
    let alias = sandbox.root.join("alias");
    let target = Target::Folder(alias.clone());
    symlink(sandbox.drive(), &alias).unwrap();
    target.check_location(&paths.home).unwrap();
    fs::remove_file(&alias).unwrap();
    symlink(&paths.home, &alias).unwrap();

    let inside = vexel_i18n::t("backup.err_inside_home");
    assert_eq!(
        set_up(paths, target.clone(), "ein Passwort"),
        Err(inside.clone())
    );
    assert!(!paths.key.exists());
    let err = Restic::new(paths, &target, &paths.key)
        .backup(&Config::default(), |_| {})
        .err();
    assert_eq!(err, Some(Failure::Other(inside.clone())));

    symlink(&paths.home, sandbox.drive().join("vexel-backup")).unwrap();
    let target = Target::Folder(sandbox.drive());
    assert_eq!(target.check_location(&paths.home), Err(inside));
}

#[test]
fn a_backup_is_due_after_the_chosen_time() {
    let at = |last| State {
        last_success: last,
        ..State::default()
    };
    let now = 100 * DAY;
    assert!(at(None).due(Interval::Daily, now));
    assert!(!at(Some(now - DAY / 2)).due(Interval::Daily, now));
    assert!(at(Some(now - DAY + 60)).due(Interval::Daily, now));
    assert!(at(Some(now - DAY / 2)).due(Interval::Hourly, now));
    // Not again and again with a target that is full.
    let failed = |ago| State {
        last_failure: Some(now - ago),
        ..at(None)
    };
    assert!(!failed(20 * 60).due(Interval::Hourly, now));
    assert!(failed(RETRY).due(Interval::Hourly, now));
    // The clock was wrong then.
    assert!(at(Some(now + 30 * DAY)).due(Interval::Weekly, now));
}

#[test]
fn a_missing_drive_is_reported_after_a_week_and_once_a_day() {
    let now = 100 * DAY;
    let mut state = State {
        last_success: Some(now - 6 * DAY),
        ..State::default()
    };
    assert!(!state.missing_notice_due(Interval::Daily, now));
    state.last_success = Some(now - 8 * DAY);
    assert!(state.missing_notice_due(Interval::Daily, now));
    assert!(!state.missing_notice_due(Interval::Weekly, now));
    state.last_notice = Some(now - DAY / 2);
    assert!(!state.missing_notice_due(Interval::Daily, now));
}

#[test]
fn drives_come_from_the_mount_table() {
    let mounts = "/dev/sda2 / btrfs rw 0 0\n\
        /dev/sdb1 /run/media/ml/Meine\\040Platte ext4 rw,nosuid 0 0\n\
        /dev/sr0 /run/media/ml/CD iso9660 ro 0 0\n\
        //nas/x /mnt/nas cifs rw 0 0\n\
        systemd-1 /mnt/auto autofs rw 0 0\n";
    assert_eq!(
        parse_mounts(mounts),
        [
            PathBuf::from("/mnt/nas"),
            PathBuf::from("/run/media/ml/Meine Platte")
        ]
    );
}

#[test]
fn a_broken_config_is_not_taken_for_none() {
    let sandbox = Sandbox::new("config");
    let paths = &sandbox.paths;
    assert_eq!(Config::load(paths).unwrap(), Config::default());
    assert_eq!(run(paths, true), Ok(Outcome::Off));
    let config = Config {
        target: Some(Target::parse("ml@nas:/x").unwrap()),
        interval: Interval::Weekly,
        ..Config::default()
    };
    config.save(paths).unwrap();
    assert_eq!(Config::load(paths).unwrap(), config);
    fs::write(&paths.config, "target = 5").unwrap();
    assert!(run(paths, true).is_err());
    assert!(schedule(paths, false, Interval::Hourly).is_err());
    assert!(set_up(paths, Target::Folder(sandbox.drive()), "ein Passwort").is_err());
    assert_eq!(fs::read_to_string(&paths.config).unwrap(), "target = 5");
    assert!(!paths.key.exists());
}

#[test]
fn failed_target_change_preserves_password_config_and_history() {
    let sandbox = Sandbox::new("target-change");
    let paths = &sandbox.paths;
    let old = Config {
        target: Some(Target::Folder(sandbox.drive())),
        ..Config::default()
    };
    let history = State {
        last_success: Some(123),
        ..State::default()
    };
    let new = Target::parse("nas:backups").unwrap();
    let key = paths.key.with_extension("key.new");
    for existing in [false, true] {
        if existing {
            old.save(paths).unwrap();
            history.save(paths).unwrap();
            config::write_private(&paths.key, "old password").unwrap();
        }
        for fail in [&paths.config, &paths.state] {
            // Simulate a failure writing the second or third file.
            let tmp = fail.with_added_extension("tmp");
            fs::create_dir_all(&tmp).unwrap();
            config::write_private(&key, "new password").unwrap();
            assert!(remember_target(paths, new.clone(), &key).is_err());
            fs::remove_dir(&tmp).unwrap();
            if existing {
                assert_eq!(Config::load(paths).unwrap(), old);
                assert_eq!(fs::read_to_string(&paths.key).unwrap(), "old password");
                assert_eq!(State::load(paths), history);
            } else {
                assert!(!paths.key.exists() && !paths.config.exists() && !paths.state.exists());
            }
        }
    }
    config::write_private(&key, "new password").unwrap();
    remember_target(paths, new.clone(), &key).unwrap();
    assert_eq!(Config::load(paths).unwrap().target, Some(new));
    assert_eq!(fs::read_to_string(&paths.key).unwrap(), "new password");
    assert_eq!(State::load(paths).last_success, None);
    assert_eq!(
        fs::read_dir(paths.key.parent().unwrap()).unwrap().count(),
        2
    );
}

#[test]
fn an_unusable_lock_is_not_a_running_backup() {
    let sandbox = Sandbox::new("bad-lock");
    let paths = &sandbox.paths;
    fs::create_dir_all(&paths.lock).unwrap();
    assert_eq!(progress(paths), None);
    assert!(run(paths, true)
        .unwrap_err()
        .contains(paths.lock.to_str().unwrap()));
}

#[test]
fn changing_the_schedule_keeps_the_target_during_a_backup() {
    let sandbox = Sandbox::new("schedule");
    let paths = &sandbox.paths;
    let config = Config {
        target: Some(Target::Folder(sandbox.drive())),
        exclude: vec!["a".to_string()],
        ..Config::default()
    };
    config.save(paths).unwrap();
    let _backup = lock(paths).unwrap().unwrap();
    schedule(paths, false, Interval::Weekly).unwrap();
    assert_eq!(
        Config::load(paths).unwrap(),
        Config {
            enabled: false,
            interval: Interval::Weekly,
            ..config
        }
    );
}

#[test]
fn only_one_backup_runs_at_a_time() {
    let sandbox = Sandbox::new("lock");
    let paths = &sandbox.paths;
    assert_eq!(progress(paths), None);
    let held = lock(paths).unwrap().unwrap();
    assert_eq!(progress(paths), Some(Progress::default()));
    assert!(set_up(paths, Target::Folder(sandbox.drive()), "ein Passwort").is_err());
    drop(held);
    assert_eq!(progress(paths), None);
}

/// The whole way with the real restic; skipped where it is not installed.
#[test]
fn files_come_back_from_a_backup() {
    let restic = |args: &[&str]| std::process::Command::new("restic").args(args).output();
    if restic(&["version"]).is_err() {
        eprintln!("skipped: restic is not installed");
        return;
    }
    let sandbox = Sandbox::new("restic");
    let paths = &sandbox.paths;
    let target = Target::Folder(sandbox.drive());
    fs::write(paths.home.join("Dokumente/brief.txt"), "Moin").unwrap();
    fs::create_dir_all(paths.home.join(".cache")).unwrap();
    fs::write(paths.home.join(".cache/weg"), "x").unwrap();

    assert!(set_up(paths, target.clone(), "kurz").is_err());
    assert!(set_up(paths, Target::Folder(paths.home.clone()), "ein Passwort").is_err());
    assert!(!paths.key.exists());
    set_up(paths, target.clone(), "ein Passwort").unwrap();
    assert_eq!(fs::metadata(&paths.key).unwrap().mode() & 0o777, 0o600);

    assert_eq!(run(paths, true), Ok(Outcome::Done));
    assert_eq!(run(paths, true), Ok(Outcome::NotDue));
    let state = State::load(paths);
    assert!(state.last_success.is_some() && state.last_tidy.is_some());
    assert!(state.last_total >= 4 && state.error.is_empty());

    // Restore only the test user's home. Its ancestors (e.g. /tmp) may be owned by
    // users that cannot be represented in a container's UID namespace.
    let back = sandbox.root.join("back");
    let repo = sandbox.drive().join("vexel-backup");
    let out = restic(&[
        "--repo",
        repo.to_str().unwrap(),
        "--password-file",
        paths.key.to_str().unwrap(),
        "restore",
        &format!("latest:{}", paths.home.display()),
        "--target",
        back.to_str().unwrap(),
    ])
    .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(back.join("Dokumente/brief.txt")).unwrap(),
        "Moin"
    );
    assert!(!back.join(".cache").exists());

    // An unreadable file: restic made a snapshot, but the CLI must not report success.
    use std::os::unix::fs::PermissionsExt;
    let restricted = paths.home.join("restricted");
    fs::write(&restricted, "private").unwrap();
    fs::set_permissions(&restricted, fs::Permissions::from_mode(0o000)).unwrap();
    if File::open(&restricted).is_err() {
        assert_eq!(
            run(paths, false),
            Err(vexel_i18n::t("backup.err_incomplete"))
        );
        let state = State::load(paths);
        assert!(state.incomplete && state.last_success.is_some());
        assert_eq!(run(paths, true), Ok(Outcome::NotDue));
    }
    fs::remove_file(restricted).unwrap();

    // What is not in any backup any more takes up no space once it is tidied up.
    let size = || {
        let out = std::process::Command::new("du")
            .arg("-sk")
            .arg(&repo)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        text.split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    let noise: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    fs::write(paths.home.join("gross"), noise).unwrap();
    let all = Restic::new(paths, &target, &paths.key);
    let before = size();
    all.backup(&Config::default(), |_| {}).ok().unwrap();
    assert!(size() > before);
    let out = restic(&[
        "--repo",
        repo.to_str().unwrap(),
        "--password-file",
        paths.key.to_str().unwrap(),
        "forget",
        "latest",
    ]);
    assert!(out.unwrap().status.success());
    let unused = size();
    all.prune().unwrap();
    assert!(size() < unused);
    fs::remove_file(paths.home.join("gross")).unwrap();

    // The drive is unplugged: its folder is empty, and it stays that way.
    let away = sandbox.root.join("away");
    fs::rename(&repo, &away).unwrap();
    assert_eq!(run(paths, false), Ok(Outcome::Missing));
    assert!(State::load(paths).missing);
    assert!(!repo.exists());
    fs::rename(&away, &repo).unwrap();
    assert_eq!(run(paths, false), Ok(Outcome::Done));
    assert!(!State::load(paths).missing);
    assert!(!State::load(paths).incomplete);

    // After a new installation: the old backup is taken over, but only with its password.
    for file in [&paths.config, &paths.key, &paths.state] {
        fs::remove_file(file).unwrap();
    }
    let wrong = set_up(paths, target.clone(), "ein anderes").unwrap_err();
    assert_eq!(wrong, vexel_i18n::t("backup.err_wrong_password"));
    assert!(Config::load(paths).unwrap().target.is_none());
    set_up(paths, target, "ein Passwort").unwrap();
}
