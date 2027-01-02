use super::*;

struct Fixture {
    home: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(tmp.path()).unwrap();
        Fixture { home, _tmp: tmp }
    }

    fn roots(&self) -> ScanRoots {
        ScanRoots::under(&self.home)
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let path = self.home.join(rel);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn file(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.home.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn bundle(&self, version: &str) -> PathBuf {
        let bundle = self.dir("Applications/Lucidos.app/Contents/Resources");
        if !version.is_empty() {
            self.file(
                "Applications/Lucidos.app/Contents/Info.plist",
                &info_plist(version),
            );
        }
        bundle.parent().unwrap().parent().unwrap().to_path_buf()
    }

    fn instance(&self, slug: &str, port: u16) {
        self.file(&format!(".lucidos/{slug}/port"), &format!("{port}\n"));
    }

    fn runtime(&self, stem: &str) -> PathBuf {
        let dir = self.dir(&format!(".lucidos/runtime/{stem}"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(&dir, self.home.join(".lucidos/runtime/current")).unwrap();
        dir
    }

    fn dev_gateway(&self) {
        self.dir(".lucidos/private/gateway");
    }

    fn checkout(&self, name: &str, release: &str) -> PathBuf {
        let repo = self.dir(&format!("code/{name}"));
        self.file(&format!("code/{name}/scripts/web-dev.sh"), "#!/bin/bash\n");
        self.file(&format!("code/{name}/RELEASE"), &format!("{release}\n"));
        repo
    }
}

fn info_plist(version: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <plist version=\"1.0\">\n<dict>\n\
         \t<key>CFBundleName</key>\n\t<string>Lucidos</string>\n\
         \t<key>CFBundleShortVersionString</key>\n\t<string>{version}</string>\n\
         </dict>\n</plist>\n"
    )
}

fn kinds(inv: &Inventory) -> Vec<InstallKind> {
    inv.installs.iter().map(|i| i.kind).collect()
}

#[test]
fn a_lone_desktop_app_is_listed_with_its_version_and_no_conflict() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(kinds(&inv), vec![InstallKind::DesktopApp]);
    assert_eq!(inv.installs[0].version.as_deref(), Some("1.2.3"));
    assert_eq!(inv.installs[0].port, Some(DEFAULT_GATEWAY_PORT));
    assert!(
        inv.conflicts.is_empty(),
        "one install can contend with nothing: {:?}",
        inv.conflicts
    );
}

#[test]
fn all_three_vehicles_are_enumerated_together() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    fx.runtime("lucidos-0.26.2-aarch64-apple-darwin");
    fx.instance("default", 5253);
    fx.dev_gateway();

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(
        kinds(&inv),
        vec![
            InstallKind::DesktopApp,
            InstallKind::HeadlessInstaller,
            InstallKind::SourceCheckout,
        ]
    );
    let instance = &inv.installs[1];
    assert_eq!(instance.version.as_deref(), Some("0.26.2"));
    assert_eq!(instance.port, Some(5253));
}

#[test]
fn a_reserved_directory_is_never_read_as_an_instance() {
    let fx = Fixture::new();
    fx.file(".lucidos/private/gateway/port", "5251\n");
    fx.file(".lucidos/runtime/port", "5252\n");
    fx.file(".lucidos/logs/port", "5252\n");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(
        kinds(&inv),
        vec![InstallKind::SourceCheckout],
        "reserved slugs are the dev gateway and the shared runtime, never instances"
    );
}

#[test]
fn an_instance_is_found_under_a_non_default_prefix_and_names_it() {
    let fx = Fixture::new();
    let extra = fx.dir("elsewhere");
    std::fs::create_dir_all(extra.join("work")).unwrap();
    std::fs::write(extra.join("work/port"), "5300\n").unwrap();
    let mut roots = fx.roots();
    roots.installer_prefixes.push(extra.clone());

    let inv = scan(&roots, &RunningProcess::default());

    let found = &inv.installs[0];
    assert_eq!(found.kind, InstallKind::HeadlessInstaller);
    assert!(
        found.name.contains(&extra.display().to_string()),
        "a non-default prefix belongs in the name: {}",
        found.name
    );
    assert!(
        found.removal.contains("--prefix"),
        "and in the command that removes it: {}",
        found.removal
    );
}

#[test]
fn a_checkout_beside_the_app_is_not_a_conflict() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    fx.dev_gateway();

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs.len(), 2);
    assert_eq!(inv.installs[0].port, Some(DEFAULT_GATEWAY_PORT));
    assert_eq!(inv.installs[1].port, Some(DEFAULT_DEV_GATEWAY_PORT));
    assert!(
        inv.conflicts.is_empty(),
        "this is the maintainer's own setup and it must never warn: {:?}",
        inv.conflicts
    );
}

#[test]
fn an_instance_and_the_app_on_one_port_conflict() {
    let fx = Fixture::new();
    fx.bundle("0.36.0");
    fx.runtime("lucidos-0.26.2-aarch64-apple-darwin");
    fx.instance("default", DEFAULT_GATEWAY_PORT);

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.conflicts.len(), 1);
    let conflict = &inv.conflicts[0];
    assert_eq!(conflict.port, DEFAULT_GATEWAY_PORT);
    assert_eq!(conflict.installs.len(), 2);
    assert!(conflict.installs[0].contains("Lucidos.app"));
    assert!(conflict.installs[1].contains("default"));
}

#[test]
fn a_conflict_fingerprint_ignores_everything_but_its_own_port() {
    let fx = Fixture::new();
    fx.bundle("0.36.0");
    fx.instance("default", DEFAULT_GATEWAY_PORT);
    let before = scan(&fx.roots(), &RunningProcess::default()).conflicts[0].fingerprint();

    fx.dev_gateway();
    fx.instance("alpha", 5300);
    fx.instance("beta", 5300);
    let inv = scan(&fx.roots(), &RunningProcess::default());
    let after = inv
        .conflicts
        .iter()
        .find(|c| c.port == DEFAULT_GATEWAY_PORT)
        .expect("the original conflict is still there")
        .fingerprint();

    assert!(!before.is_empty(), "the trap has a fingerprint");
    assert_eq!(
        before, after,
        "an acknowledged conflict stays acknowledged when another port starts fighting"
    );
    let other = inv.conflicts.iter().find(|c| c.port == 5300).unwrap();
    assert_ne!(
        other.fingerprint(),
        after,
        "a different port is a different thing to say"
    );
}

#[test]
fn the_data_dir_separates_two_instances_off_one_runtime() {
    let fx = Fixture::new();
    let runtime = fx.runtime("lucidos-1.2.3-aarch64-apple-darwin");
    fx.instance("alpha", 5252);
    fx.instance("beta", 5253);
    let running = RunningProcess {
        exe: Some(runtime.join("lucidos-gateway")),
        data_dir: Some(fx.home.join(".lucidos/beta")),
    };

    let inv = scan(&fx.roots(), &running);

    let flags: Vec<bool> = inv.installs.iter().map(|i| i.running_here).collect();
    assert_eq!(
        flags,
        vec![false, true],
        "the executable is shared, so only the data dir can tell them apart"
    );
}

#[test]
fn a_checkout_is_located_from_the_running_binary() {
    let fx = Fixture::new();
    fx.dev_gateway();
    let repo = fx.checkout("lucidos", "1.2.3");
    let running = RunningProcess {
        exe: Some(repo.join(".launch/debug/plain/lucidos-gateway")),
        data_dir: Some(fx.home.join(".lucidos/private/gateway")),
    };

    let inv = scan(&fx.roots(), &running);

    let checkout = &inv.installs[0];
    assert_eq!(checkout.root.as_deref(), Some(repo.as_path()));
    assert_eq!(checkout.version.as_deref(), Some("1.2.3"));
    assert!(checkout.name.contains("lucidos"));
    assert!(checkout.running_here);
}

#[test]
fn a_checkout_nobody_runs_is_still_reported_without_its_path() {
    let fx = Fixture::new();
    fx.dev_gateway();

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let checkout = &inv.installs[0];
    assert_eq!(checkout.kind, InstallKind::SourceCheckout);
    assert_eq!(checkout.root, None);
    assert_eq!(checkout.version, None);
    assert_eq!(checkout.port, Some(DEFAULT_DEV_GATEWAY_PORT));
    assert!(!checkout.running_here);
}

#[test]
fn a_bundle_with_no_readable_plist_reports_no_version() {
    let fx = Fixture::new();
    fx.bundle("");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(kinds(&inv), vec![InstallKind::DesktopApp]);
    assert_eq!(
        inv.installs[0].version, None,
        "an unknown version is a gap, never a guess"
    );
}

#[test]
fn bundle_short_version_reads_the_xml_form_and_refuses_anything_else() {
    let fx = Fixture::new();
    let good = fx.file("good.plist", &info_plist("1.2.3"));
    assert_eq!(bundle_short_version(&good).as_deref(), Some("1.2.3"));

    let empty = fx.file("empty.plist", &info_plist(""));
    assert_eq!(bundle_short_version(&empty), None);

    let other_key = fx.file(
        "other.plist",
        "<plist><dict><key>CFBundleVersion</key><string>9</string></dict></plist>",
    );
    assert_eq!(bundle_short_version(&other_key), None);

    let truncated = fx.file(
        "truncated.plist",
        "<key>CFBundleShortVersionString</key>\n<string>1.0",
    );
    assert_eq!(bundle_short_version(&truncated), None);

    assert_eq!(bundle_short_version(&fx.home.join("absent.plist")), None);
}

#[test]
fn runtime_stem_version_splits_at_the_first_dash_after_the_prefix() {
    assert_eq!(
        runtime_stem_version("lucidos-1.2.3-aarch64-apple-darwin").as_deref(),
        Some("1.2.3")
    );
    assert_eq!(
        runtime_stem_version("lucidos-0.26.2-x86_64-unknown-linux-gnu").as_deref(),
        Some("0.26.2")
    );
    assert_eq!(runtime_stem_version("current"), None);
    assert_eq!(runtime_stem_version("lucidos-1.2.3"), None);
    assert_eq!(
        runtime_stem_version("lucidos-main-aarch64-apple-darwin"),
        None
    );
    assert_eq!(runtime_stem_version("lucidos--aarch64-apple-darwin"), None);
}

#[test]
fn an_ambiguous_runtime_yields_no_version_rather_than_directory_order() {
    let fx = Fixture::new();
    fx.dir(".lucidos/runtime/lucidos-0.26.2-aarch64-apple-darwin");
    fx.dir(".lucidos/runtime/lucidos-1.2.3-aarch64-apple-darwin");
    fx.instance("default", 5252);

    assert_eq!(current_runtime_dir(&fx.home.join(".lucidos")), None);
    let inv = scan(&fx.roots(), &RunningProcess::default());
    assert_eq!(inv.installs[0].version, None);
}

#[test]
fn one_runtime_with_no_current_link_is_unambiguous() {
    let fx = Fixture::new();
    fx.dir(".lucidos/runtime/lucidos-0.31.0-aarch64-apple-darwin");
    fx.instance("default", 5252);

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs[0].version.as_deref(), Some("0.31.0"));
}

#[test]
fn a_persisted_engine_port_overrides_the_stable_default() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    fx.file(
        "Library/Application Support/com.lucidos.app/config/engine-port",
        "5299\n",
    );

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs[0].port, Some(5299));
    assert!(inv.installs[0].data_dir.is_some());
}

#[test]
fn a_data_folder_linked_to_an_unmounted_disk_is_still_listed() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    let app = fx
        .dir("Library/Application Support")
        .join("com.lucidos.app");
    let checkout = fx.dir(".lucidos/private").join("gateway");
    for folder in [&app, &checkout] {
        std::os::unix::fs::symlink(fx.home.join("unmounted"), folder).unwrap();
    }

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let folders: Vec<_> = inv.installs.iter().map(|i| i.data_dir.clone()).collect();
    assert_eq!(folders, vec![Some(app), Some(checkout)]);
}

#[test]
fn an_instance_linked_to_an_unmounted_disk_is_listed_without_a_unit() {
    let fx = Fixture::new();
    let prefix = fx.dir(".lucidos");
    let link = |target: &Path, name: &str| {
        let path = prefix.join(name);
        std::os::unix::fs::symlink(target, &path).unwrap();
        path
    };
    let unmounted = fx.home.join("unmounted");
    let expected = vec![
        Some(link(&prefix.join("dead-mount"), "dead-mount")),
        Some(link(&fx.dir("empty-mount-point"), "default")),
        Some(link(&unmounted, "second")),
    ];
    for other in [
        "current",
        "old.bak",
        "codex",
        "workspaces",
        "knowhow",
        "private",
        "run",
    ] {
        link(&unmounted, other);
    }
    fx.dir(".lucidos/empty");
    let notes = fx.file("notes/todo.md", "");
    link(notes.parent().unwrap(), "notes");
    link(&notes, "todo");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let folders: Vec<_> = inv.installs.iter().map(|i| i.data_dir.clone()).collect();
    assert_eq!(folders, expected);
    assert!(inv.installs.iter().all(|i| i.port.is_none()));
}

#[test]
fn an_instance_folder_that_cannot_be_read_is_listed_without_a_unit() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    fx.instance("default", 5300);
    let folder = fx.home.join(".lucidos/default");
    let set_mode = |mode| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(0o000);

    let inv = scan(&fx.roots(), &RunningProcess::default());

    set_mode(0o700);
    assert_eq!(inv.installs.len(), 1);
    assert_eq!(inv.installs[0].data_dir, Some(folder.clone()));
}

#[test]
fn an_unreadable_port_marker_leaves_the_port_unknown() {
    let fx = Fixture::new();
    fx.file(".lucidos/default/port", "not-a-port\n");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs[0].port, None);
    assert!(
        inv.conflicts.is_empty(),
        "an unknown port contends with nothing"
    );
}

#[test]
fn every_job_that_can_start_an_install_is_named() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    fx.file("Library/LaunchAgents/com.lucidos.engine.plist", "<plist/>");
    fx.file("Library/LaunchAgents/com.lucidos.client.plist", "<plist/>");
    fx.instance("default", 5253);
    fx.file(
        "Library/LaunchAgents/com.lucidos.gateway.default.plist",
        "<plist/>",
    );
    fx.file(
        ".config/systemd/user/lucidos-gateway-default.service",
        "[Unit]\n",
    );

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let app_labels: Vec<&str> = inv.installs[0]
        .agents
        .iter()
        .map(|a| a.label.as_str())
        .collect();
    assert_eq!(app_labels, vec![SERVICE_AGENT_LABEL, LOGIN_AGENT_LABEL]);
    let instance = &inv.installs[1];
    assert_eq!(instance.agents.len(), 2);
    assert_eq!(instance.agents[0].manager, AgentManager::Launchd);
    assert_eq!(instance.agents[1].manager, AgentManager::Systemd);
}

fn service_sh(script: &str, args: &[&str]) -> String {
    let lib = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/lib/service.sh");
    let out = std::process::Command::new("bash")
        .args(["-c", &format!(". \"$0\"; {script}"), lib])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn plist(prefix: &Path, data: &Path) -> String {
    service_sh(
        r#"service_launchd_plist l gw "$2" o e "$(service_runtime_env_pairs "$1/runtime/current" "$2" 5300)""#,
        &[prefix.to_str().unwrap(), data.to_str().unwrap()],
    )
}

const PLIST: &str = "Library/LaunchAgents/com.lucidos.gateway.default.plist";

#[test]
fn a_unit_reads_the_same_here_and_in_the_installer() {
    let fx = Fixture::new();
    let prefix = Path::new("/srv/100% \"mine\" & <co>");
    let data = Path::new("/mnt/a b/50%% \\ \"q\" &amp; 'x'");
    let args = [prefix.to_str().unwrap(), data.to_str().unwrap()];
    fx.file(PLIST, &plist(prefix, data));
    fx.file(
        ".config/systemd/user/lucidos-gateway-default.service",
        &service_sh(
            r#"service_systemd_unit gw "$2" "$(service_runtime_env_pairs "$1/runtime/current" "$2" 5300)""#,
            &args,
        ),
    );

    let units = installer_units(&fx.roots());

    assert_eq!(units.len(), 2);
    for unit in units {
        assert_eq!(unit.data_dir.as_deref(), Some(data), "{unit:?}");
        assert_eq!(unit.prefix.as_deref(), Some(prefix), "{unit:?}");
        let shell = service_sh(
            r#"service_read_unit "$1" "$2"; printf '%s\n%s' "$SERVICE_UNIT_DATA" "$SERVICE_UNIT_PREFIX""#,
            &[
                match unit.agent.manager {
                    AgentManager::Launchd => "launchd",
                    AgentManager::Systemd => "systemd-user",
                },
                unit.agent.path.to_str().unwrap(),
            ],
        );
        assert_eq!(shell, format!("{}\n{}", args[1], args[0]));
    }
}

#[test]
fn a_unit_is_an_instance_whatever_its_prefix_and_folder() {
    let fx = Fixture::new();
    let prefix = fx.dir("elsewhere");
    let data = fx.file("mnt/data/port", "5300\n");
    let data = data.parent().unwrap();
    fx.file(PLIST, &plist(&prefix, data));
    let running = RunningProcess {
        exe: None,
        data_dir: Some(data.to_path_buf()),
    };

    let inv = scan(&fx.roots(), &running);

    assert_eq!(inv.installs.len(), 1);
    let found = &inv.installs[0];
    assert_eq!(found.data_dir.as_deref(), Some(data));
    assert_eq!(found.port, Some(5300));
    assert_eq!(found.agents.len(), 1);
    assert!(found.running_here);
    assert!(found.name.contains("mnt/data"), "{}", found.name);
    assert!(found.removal.contains("--name default --prefix"));
}

#[test]
fn a_leftover_folder_does_not_borrow_the_service_or_contend_for_its_port() {
    let fx = Fixture::new();
    fx.instance("default", 5300);
    let data = fx.file("mnt/data/port", "5300\n");
    fx.file(
        PLIST,
        &plist(&fx.home.join(".lucidos"), data.parent().unwrap()),
    );

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let agents: Vec<usize> = inv.installs.iter().map(|i| i.agents.len()).collect();
    assert_eq!(agents, vec![0, 1]);
    assert!(inv.conflicts.is_empty(), "{:?}", inv.conflicts);
}

#[test]
fn a_subfolder_that_is_another_instances_data_is_listed_once() {
    let fx = Fixture::new();
    fx.instance("odd", 5300);
    let prefix = fx.home.join(".lucidos");
    fx.file(PLIST, &plist(&prefix, &prefix.join("odd")));

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs.len(), 1);
    assert!(inv.installs[0].name.contains("\"default\""));
}

#[test]
fn a_unit_with_an_unreadable_folder_is_listed_without_one() {
    let fx = Fixture::new();
    fx.instance("default", 5300);
    let good = plist(&fx.home.join(".lucidos"), Path::new("/mnt/data"));
    let edited = good.replace(
        "<key>LUCIDOS_GATEWAY_DATA</key>",
        "<key>LUCIDOS_GATEWAY_DATA</key> <!-- edited -->",
    );
    for text in [edited, good.replace("/mnt/data", "data")] {
        fx.file(PLIST, &text);
        let inv = scan(&fx.roots(), &RunningProcess::default());
        let unit = inv.installs.iter().find(|i| !i.agents.is_empty()).unwrap();
        assert_eq!(unit.data_dir, None);
    }
}

#[test]
fn a_second_bundle_the_uninstaller_does_not_trash_is_a_leftover() {
    let fx = Fixture::new();
    let running = fx.bundle("1.2.3");
    let other = fx.dir("Applications2/Lucidos.app/Contents");
    let mut roots = fx.roots();
    roots
        .application_dirs
        .push(other.parent().unwrap().parent().unwrap().to_path_buf());
    let me = RunningProcess {
        exe: Some(running.join("Contents/MacOS/Lucidos")),
        data_dir: None,
    };

    let inv = scan(&roots, &me);
    let report = leftovers_report(&inv, |i| i.running_here).join("\n");

    assert_eq!(inv.installs.len(), 2);
    assert!(
        report.contains("Applications2"),
        "the bundle nobody trashed is still on the machine: {report}"
    );
    assert_eq!(
        report.matches("Lucidos.app").count(),
        1,
        "and the one being removed is not reported as left behind"
    );
}

#[test]
fn the_leftovers_report_names_what_this_uninstaller_cannot_remove() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");
    fx.runtime("lucidos-0.26.2-aarch64-apple-darwin");
    fx.instance("default", DEFAULT_GATEWAY_PORT);
    fx.file(
        "Library/LaunchAgents/com.lucidos.gateway.default.plist",
        "<plist/>",
    );

    let inv = scan(&fx.roots(), &RunningProcess::default());
    let report = leftovers_report(&inv, |i| i.kind == InstallKind::DesktopApp).join("\n");

    assert!(!report.contains("Lucidos.app"), "the app removes itself");
    assert!(report.contains("install.sh instance \"default\""));
    assert!(report.contains("version 0.26.2"));
    assert!(report.contains(".lucidos/default"));
    assert!(report.contains("com.lucidos.gateway.default.plist"));
    assert!(report.contains("--uninstall --name default"));
}

#[test]
fn the_leftovers_report_is_empty_when_nothing_is_left() {
    let fx = Fixture::new();
    fx.bundle("1.2.3");

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert!(leftovers_report(&inv, |i| i.kind == InstallKind::DesktopApp).is_empty());
}

#[test]
fn a_removal_command_quotes_a_slug_that_needs_it() {
    let default = Path::new("/home/u/.lucidos");
    assert_eq!(
        installer_removal(default, "work", default),
        "curl -fsSL https://lucidos.dev/install.sh | sh -s -- --uninstall --name work"
    );
    let odd = Path::new("/opt/lucidos prefix");
    assert!(installer_removal(odd, "a b", default).contains("--name 'a b'"));
    assert!(installer_removal(odd, "a b", default).contains("--prefix '/opt/lucidos prefix'"));
}

#[test]
fn no_execute_and_no_write() {
    let source = include_str!("lib.rs");
    for forbidden in [
        "Command",
        "std::process",
        "fs::write",
        "fs::remove",
        "fs::create_dir",
        "fs::rename",
        "fs::copy",
        "File::create",
        "OpenOptions",
        "unsafe",
    ] {
        assert!(
            !source.contains(forbidden),
            "the scanner must not reach for `{forbidden}`: it reads, and nothing else"
        );
    }
}

#[test]
#[ignore = "describes the machine it runs on, not the code"]
fn describe_this_machine() {
    let inventory = scan_this_machine(None);
    for install in &inventory.installs {
        println!(
            "{} [{}] version {} port {}{}",
            install.name,
            install.kind.label(),
            install.version.as_deref().unwrap_or("unknown"),
            install
                .port
                .map(|p| p.to_string())
                .unwrap_or_else(|| "unknown".into()),
            if install.running_here {
                " (this process)"
            } else {
                ""
            },
        );
        for agent in &install.agents {
            println!("    starts itself: {}", agent.path.display());
        }
        println!("    remove with:   {}", install.removal);
    }
    for conflict in &inventory.conflicts {
        println!(
            "CONFLICT on port {}: {}",
            conflict.port,
            conflict.installs.join(" and ")
        );
    }
    println!("conflicts: {}", inventory.conflicts.len());
}

#[test]
fn a_leftover_folder_is_removed_by_a_command_that_spares_the_service() {
    let fx = Fixture::new();
    fx.instance("default", 5300);
    let data = fx.file("mnt/data/port", "5300\n");
    fx.file(
        PLIST,
        &plist(&fx.home.join(".lucidos"), data.parent().unwrap()),
    );

    let inv = scan(&fx.roots(), &RunningProcess::default());

    let leftover = inv.installs.iter().find(|i| i.agents.is_empty()).unwrap();
    let service = inv.installs.iter().find(|i| !i.agents.is_empty()).unwrap();
    assert_ne!(leftover.removal, service.removal);
    let folder = fx.home.join(".lucidos/default");
    assert!(
        leftover.removal.contains(&format!(
            "LUCIDOS_GATEWAY_DATA={}",
            shell_quote(&folder.to_string_lossy())
        )) && leftover.removal.contains("--purge"),
        "{}",
        leftover.removal
    );
}

#[test]
fn a_service_whose_runtime_moved_reports_the_runtime_it_runs() {
    let fx = Fixture::new();
    fx.instance("default", 5300);
    let moved = fx.dir("elsewhere");
    let runtime = fx.dir("elsewhere/runtime/lucidos-9.9.9");
    std::os::unix::fs::symlink(&runtime, moved.join("runtime/current")).unwrap();
    fx.file(PLIST, &plist(&moved, &fx.home.join(".lucidos/default")));

    let inv = scan(&fx.roots(), &RunningProcess::default());

    assert_eq!(inv.installs.len(), 1, "{:#?}", inv.installs);
    let found = &inv.installs[0];
    assert_eq!(found.agents.len(), 1);
    assert_eq!(found.root.as_deref(), Some(runtime.as_path()));
    assert!(found.removal.contains("--prefix"), "{}", found.removal);
}
