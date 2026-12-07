//! Detection, persistence and run-state tests (pure), and the panel in a test window.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, TestAppContext};
use panel_api::{PanelCtx, PanelZone, WidthClass};
use theme::Theme;
use ui_kit::testing::{click_id, open_window};

use crate::detect::{suggest, unsaved};
use crate::model::{Launcher, LauncherFile, format_env, is_within, parse_env};
use crate::ports::{PortInUse, Signal, port_in_use, scan, url_in_line};
use crate::runs::{
    HostFn, LauncherAction, Launchers, PanelRequest, RESTART_TIMEOUT, RestartStep, RestartWait,
    RunState, Runs,
};
use crate::view::LauncherPanel;

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn commands(dir: &Path) -> Vec<(String, String)> {
    suggest(dir)
        .into_iter()
        .map(|s| {
            let rel = s
                .cwd
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            (rel, s.command)
        })
        .collect()
}

fn job(name: &str, command: &str, project: Option<&str>) -> Launcher {
    Launcher {
        name: name.into(),
        command: command.into(),
        project: project.map(PathBuf::from),
        ..Launcher::default()
    }
}

// ---- detection ---------------------------------------------------------------------------

#[test]
fn package_json_scripts_use_the_lockfile_manager() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "package.json",
        r#"{"scripts":{"dev":"vite","build":"tsc","start":"node ."}}"#,
    );
    assert_eq!(
        commands(d.path()),
        vec![
            ("".into(), "npm run dev".into()),
            ("".into(), "npm start".into())
        ]
    );
    write(d.path(), "pnpm-lock.yaml", "");
    let c = commands(d.path());
    assert_eq!(c[0].1, "pnpm dev");
    assert_eq!(c[1].1, "pnpm start");
}

#[test]
fn a_monorepo_finds_each_react_app_in_its_folder() {
    let d = tempfile::tempdir().unwrap();
    for app in ["web", "admin"] {
        write(
            d.path(),
            &format!("{app}/package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        );
    }
    write(
        d.path(),
        "node_modules/x/package.json",
        r#"{"scripts":{"dev":"x"}}"#,
    );
    write(
        d.path(),
        ".hidden/package.json",
        r#"{"scripts":{"dev":"x"}}"#,
    );
    let c = commands(d.path());
    assert_eq!(
        c,
        vec![
            ("admin".into(), "npm run dev".into()),
            ("web".into(), "npm run dev".into())
        ]
    );
    assert_eq!(suggest(d.path())[0].name, "admin · dev");
}

#[test]
fn dotnet_suggests_runnable_projects_only() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "Api/Api.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk.Web"></Project>"#,
    );
    write(
        d.path(),
        "Tool/Tool.csproj",
        "<Project><PropertyGroup><OutputType>Exe</OutputType></PropertyGroup></Project>",
    );
    write(
        d.path(),
        "Lib/Lib.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk"></Project>"#,
    );
    write(
        d.path(),
        "Tests/Tests.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk.Web"><ItemGroup><PackageReference Include="Microsoft.NET.Test.Sdk"/></ItemGroup></Project>"#,
    );
    let c = commands(d.path());
    assert_eq!(
        c,
        vec![
            ("Api".into(), "dotnet run".into()),
            ("Api".into(), "dotnet watch run".into()),
            ("Tool".into(), "dotnet run".into()),
        ]
    );
}

#[test]
fn several_projects_in_one_folder_name_the_project() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "A.csproj",
        "<Project><PropertyGroup><OutputType>Exe</OutputType></PropertyGroup></Project>",
    );
    write(
        d.path(),
        "B.csproj",
        "<Project><PropertyGroup><OutputType>Exe</OutputType></PropertyGroup></Project>",
    );
    let c = commands(d.path());
    assert_eq!(c[0].1, "dotnet run --project A.csproj");
    assert_eq!(c[1].1, "dotnet run --project B.csproj");
}

#[test]
fn docker_django_and_uvicorn() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "compose.yaml", "services: {}");
    write(d.path(), "svc/manage.py", "");
    write(
        d.path(),
        "fast/requirements.txt",
        "fastapi\nuvicorn[standard]\n",
    );
    write(d.path(), "fast/app/main.py", "");
    write(d.path(), "lib/requirements.txt", "fastapi\n");
    let c = commands(d.path());
    assert!(c.contains(&("".into(), "docker compose up".into())));
    assert!(c.contains(&("svc".into(), "python manage.py runserver".into())));
    assert!(c.contains(&("fast".into(), "uvicorn app.main:app --reload".into())));
    assert_eq!(
        c.len(),
        3,
        "a folder with no entry point suggests nothing: {c:?}"
    );
}

#[test]
fn a_broken_package_json_is_ignored() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "package.json", "{ not json");
    assert!(suggest(d.path()).is_empty());
}

#[test]
fn accepting_a_suggestion_stores_a_relative_folder_and_hides_it() {
    let d = tempfile::tempdir().unwrap();
    write(
        d.path(),
        "web/package.json",
        r#"{"scripts":{"dev":"vite"}}"#,
    );
    let found = suggest(d.path());
    let launcher = found[0].clone().into_launcher(d.path());
    assert_eq!(launcher.cwd.as_deref(), Some(Path::new("web")));
    assert_eq!(launcher.resolved_cwd().unwrap(), d.path().join("web"));
    assert!(unsaved(&found, &[launcher]).is_empty());
}

// ---- model and persistence -----------------------------------------------------------------

#[test]
fn launchers_survive_a_restart_and_ids_do_not_repeat() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("launchers.json");
    let mut file = LauncherFile::open(&path).unwrap();
    let mut tunnel = job(
        "DB tunnel",
        "aws ssm start-session --target i-0abc --profile dev",
        None,
    );
    tunnel.env = vec![("AWS_PROFILE".into(), "dev".into())];
    let a = file.upsert(tunnel).unwrap();
    let mut web = job("web", "npm run dev", Some("C:\\src\\shop"));
    web.cwd = Some("web".into());
    let b = file.upsert(web).unwrap();
    assert_ne!(a, b);
    file.remove(a).unwrap();
    let c = file
        .upsert(job("api", "dotnet run", Some("C:\\src\\shop")))
        .unwrap();
    assert!(c > b, "an id is never reused while a later one exists");

    let back = LauncherFile::open(&path).unwrap();
    assert_eq!(back.items().len(), 2);
    assert_eq!(back.get(b).unwrap().cwd.as_deref(), Some(Path::new("web")));
    assert!(back.get(a).is_none());
}

#[test]
fn editing_replaces_in_place() {
    let d = tempfile::tempdir().unwrap();
    let mut file = LauncherFile::open(&d.path().join("l.json")).unwrap();
    let id = file.upsert(job("x", "one", None)).unwrap();
    let mut edited = file.get(id).unwrap().clone();
    edited.command = "  two  ".into();
    assert_eq!(file.upsert(edited).unwrap(), id);
    assert_eq!(file.items().len(), 1);
    assert_eq!(file.get(id).unwrap().command, "two");
}

#[test]
fn a_corrupt_file_is_moved_aside_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("launchers.json");
    std::fs::write(&path, "{ broken").unwrap();
    let mut file = LauncherFile::open_or_quarantine(&path);
    assert!(file.items().is_empty());
    assert_eq!(
        std::fs::read_to_string(d.path().join("launchers.json.bad")).unwrap(),
        "{ broken"
    );
    file.upsert(job("x", "y", None)).unwrap();
    assert_eq!(LauncherFile::open(&path).unwrap().items().len(), 1);
}

#[test]
fn validation_and_env_text() {
    assert!(job("", "x", None).problem().is_some());
    assert!(job("n", "  ", None).problem().is_some());
    assert!(job("n", "a\nb", None).problem().is_some());
    assert!(job("n", "npm run dev", None).problem().is_none());
    let mut bad = job("n", "x", None);
    bad.env = vec![("A B".into(), "1".into())];
    assert!(bad.problem().is_some());

    let env = parse_env("# aws\nAWS_PROFILE=dev\n\nURL=http://x/?a=b\n");
    assert_eq!(
        env,
        vec![
            ("AWS_PROFILE".into(), "dev".into()),
            ("URL".into(), "http://x/?a=b".into())
        ]
    );
    assert_eq!(parse_env(&format_env(&env)), env);
}

#[test]
fn projects_match_regardless_of_case_and_separators() {
    let l = job("n", "x", Some("C:\\Src\\Shop"));
    assert!(l.belongs_to(Path::new("c:/src/shop")));
    assert!(
        l.belongs_to(Path::new("C:\\src\\shop\\web")),
        "a folder inside the project"
    );
    assert!(!l.belongs_to(Path::new("C:\\src\\shop2")));
    assert!(!job("g", "x", None).belongs_to(Path::new("C:\\src\\shop")));
    assert!(is_within(Path::new("a/b"), Path::new("A")));
}

#[test]
fn the_working_folder_follows_the_project() {
    let mut l = job("n", "x", Some("C:\\src\\shop"));
    assert_eq!(l.resolved_cwd().unwrap(), PathBuf::from("C:\\src\\shop"));
    l.cwd = Some("api".into());
    assert_eq!(
        l.resolved_cwd().unwrap(),
        PathBuf::from("C:\\src\\shop").join("api")
    );
    l.cwd = Some(PathBuf::from("D:\\other"));
    assert_eq!(l.resolved_cwd().unwrap(), PathBuf::from("D:\\other"));
    assert_eq!(job("g", "x", None).resolved_cwd(), None);
}

// ---- ports -----------------------------------------------------------------------------------

#[test]
fn real_dev_server_lines_announce_a_local_url() {
    let yes = [
        ("  Local:   http://localhost:5173/", "http://localhost:5173/"),
        (
            "  ➜  Local:   http://localhost:5173/",
            "http://localhost:5173/",
        ),
        (
            "Uvicorn running on http://127.0.0.1:8000 (Press CTRL+C to quit)",
            "http://127.0.0.1:8000",
        ),
        (
            "INFO:     Uvicorn running on http://0.0.0.0:8000 (Press CTRL+C to quit)",
            "http://localhost:8000",
        ),
        (
            "Starting development server at http://127.0.0.1:8000/",
            "http://127.0.0.1:8000/",
        ),
        ("Listening on 0.0.0.0:3000", "http://localhost:3000"),
        ("Listening on [::]:3000", "http://localhost:3000"),
        ("listening at http://0.0.0.0:8000", "http://localhost:8000"),
        (
            "Now listening on: https://localhost:7001",
            "https://localhost:7001",
        ),
        (
            "Now listening on: http://[::]:5000",
            "http://localhost:5000",
        ),
        ("  http://localhost:3000  ", "http://localhost:3000"),
        ("Serving at http://localhost:8080, ready", "http://localhost:8080"),
    ];
    for (line, want) in yes {
        assert_eq!(url_in_line(line).as_deref(), Some(want), "{line}");
    }
}

#[test]
fn a_remote_or_incomplete_address_is_not_the_launcher_server() {
    let no = [
        "Network: http://192.168.1.5:5173/",
        "http://10.0.0.4:3000",
        "https://example.com:443/x",
        "see http://localhost.example.com:3000",
        "Running tests at 12:30",
        "PID 5173: done",
        "version 1.2.3.4:5678",
        "ssh://localhost:22",
        "see http:// and https://.",
        "ready in 4321 ms",
    ];
    for line in no {
        assert_eq!(url_in_line(line), None, "{line}");
    }
}

#[test]
fn ansi_and_carriage_returns_do_not_hide_the_url() {
    assert_eq!(
        url_in_line("\u{1b}[32m  Local:\u{1b}[0m   \u{1b}[36mhttp://localhost:5173/\u{1b}[0m")
            .as_deref(),
        Some("http://localhost:5173/")
    );
    assert_eq!(
        url_in_line("\u{1b}]8;;https://x\u{1b}\\http://localhost:3000\u{1b}[0m").as_deref(),
        Some("http://localhost:3000")
    );
    assert_eq!(
        url_in_line("starting\r  Local: http://localhost:4321/").as_deref(),
        Some("http://localhost:4321/")
    );
}

#[test]
fn a_taken_port_is_reported_with_its_number_when_the_line_names_it() {
    let cases = [
        (
            "Error: listen EADDRINUSE: address already in use :::3000",
            Some(3000),
        ),
        (
            "Failed to bind to address http://127.0.0.1:5000: address already in use.",
            Some(5000),
        ),
        ("Port 3000 already in use", Some(3000)),
        (
            "ERROR: [Errno 98] error while attempting to bind on address ('127.0.0.1', 8000): address already in use",
            Some(8000),
        ),
        (
            "OSError: Only one usage of each socket address (protocol/network address/port) is normally permitted.",
            None,
        ),
        ("error: address already in use", None),
    ];
    for (line, want) in cases {
        assert_eq!(
            port_in_use(line),
            Some(PortInUse { port: want }),
            "{line}"
        );
    }
    for line in ["all good", "VITE ready", "Port 3000 is in use, trying another one"] {
        assert_eq!(port_in_use(line), None, "{line}");
    }
}

#[test]
fn a_block_prefers_the_url_over_an_earlier_clash() {
    let block = "Error: listen EADDRINUSE: address already in use :::5173\n  Local: http://localhost:5174/";
    assert_eq!(
        scan(block),
        Some(Signal::Url("http://localhost:5174/".into()))
    );
    assert_eq!(
        scan("Error: listen EADDRINUSE: address already in use :::3000"),
        Some(Signal::PortInUse(PortInUse { port: Some(3000) }))
    );
    assert_eq!(scan("nothing to see"), None);
}

#[test]
fn only_the_first_url_survives_until_a_restart() {
    let mut runs = Runs::default();
    assert!(!runs.note_output(1, "Local: http://localhost:5173/"));
    runs.started(1, 10);
    assert!(runs.note_output(1, "Local: http://localhost:5173/"));
    assert!(!runs.note_output(1, "Local: http://localhost:5174/"));
    assert_eq!(runs.url(1), Some("http://localhost:5173/"));
    assert_eq!(runs.conflict(1), None);

    // A crash later is noted, and a new URL on the same run clears it.
    assert!(runs.note_output(
        1,
        "Error: listen EADDRINUSE: address already in use :::5173"
    ));
    assert_eq!(runs.conflict(1), Some(PortInUse { port: Some(5173) }));
    assert!(runs.note_output(1, "Local: http://localhost:3000/"));
    assert_eq!(runs.url(1), Some("http://localhost:5173/"));
    assert_eq!(runs.conflict(1), None);

    // A restart clears both.
    runs.started(1, 11);
    assert_eq!(runs.url(1), None);
    assert_eq!(runs.conflict(1), None);
}

// ---- run state -------------------------------------------------------------------------------

#[test]
fn a_run_follows_its_tab() {
    let mut runs = Runs::default();
    assert_eq!(runs.state(1), RunState::Stopped);
    runs.started(1, 10);
    assert_eq!(runs.state(1), RunState::Running);
    // The tab has not reported the command yet: still running, not "ended".
    assert!(!runs.sync(|_| Some(false)));
    assert_eq!(runs.state(1), RunState::Running);
    // It reported it, then it ended.
    assert!(runs.sync(|_| Some(true)), "armed -> started is a change");
    assert!(runs.sync(|_| Some(false)));
    assert_eq!(runs.state(1), RunState::Idle);
    // Run again in the same tab.
    runs.started(1, 10);
    assert_eq!(runs.state(1), RunState::Running);
    // The tab closes.
    assert!(runs.sync(|_| None));
    assert_eq!(runs.state(1), RunState::Stopped);
    assert_eq!(runs.tab(1), None);
}

// ---- the panel -------------------------------------------------------------------------------

fn ctx(root: &Path) -> PanelCtx {
    PanelCtx::new(PanelZone::Sidebar, WidthClass::Regular, Theme::dark())
        .with_project_root(root.to_path_buf())
}

#[gpui::test]
fn the_panel_runs_and_stops_through_the_host(cx: &mut TestAppContext) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let mut saved = job("web", "npm run dev", Some(&root.to_string_lossy()));
    saved.id = 0;
    let file = LauncherFile::open(&d.path().join("launchers.json")).unwrap();
    let model = cx.new(|_| Launchers::new(file));
    let id = model.update(cx, |m, cx| m.upsert(saved, cx)).unwrap();
    let seen: Rc<RefCell<Vec<LauncherAction>>> = Rc::default();
    let log = seen.clone();
    let host: HostFn = Rc::new(move |a, _| log.borrow_mut().push(a));
    let (_panel, vcx) = open_window(cx, |window, cx| {
        LauncherPanel::new(ctx(&root), model.clone(), host, window, cx)
    });
    click_id(vcx, &format!("launcher-play-{id}"));
    assert!(matches!(seen.borrow().last(), Some(LauncherAction::Run(l)) if l.id == id));

    vcx.update(|_, cx| model.update(cx, |m, cx| m.started(id, 7, cx)));
    vcx.run_until_parked();
    click_id(vcx, &format!("launcher-stop-{id}"));
    assert_eq!(seen.borrow().last(), Some(&LauncherAction::Stop(id)));
}

// ---- restart wait ----------------------------------------------------------------------------

#[test]
fn a_restart_types_as_soon_as_the_command_ends() {
    use std::time::Duration;
    let mut w = RestartWait::default();
    let tick = Duration::from_millis(100);
    assert_eq!(w.poll(tick, false), RestartStep::Wait);
    assert_eq!(w.poll(tick, false), RestartStep::Wait);
    assert_eq!(w.poll(tick, true), RestartStep::Type);
}

#[test]
fn a_restart_that_hangs_sends_ctrl_c_again_then_types_anyway() {
    use std::time::Duration;
    let mut w = RestartWait::default();
    let sec = Duration::from_secs(1);
    for _ in 0..9 {
        assert_eq!(w.poll(sec, false), RestartStep::Wait);
    }
    assert_eq!(w.poll(sec, false), RestartStep::CtrlC, "10 s: Ctrl+C again, once");
    assert_eq!(w.poll(Duration::from_millis(500), false), RestartStep::Wait);
    assert_eq!(w.poll(Duration::from_millis(500), false), RestartStep::Type);
}

#[test]
fn a_restart_stops_waiting_when_it_ends_after_the_second_ctrl_c() {
    use std::time::Duration;
    let mut w = RestartWait::default();
    assert_eq!(w.poll(RESTART_TIMEOUT, false), RestartStep::CtrlC);
    assert_eq!(w.poll(Duration::from_millis(100), true), RestartStep::Type);
}

#[gpui::test]
fn a_request_from_the_sidebar_opens_the_form_on_that_project(cx: &mut TestAppContext) {
    let d = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let file = LauncherFile::open(&d.path().join("launchers.json")).unwrap();
    let model = cx.new(|_| Launchers::new(file));
    let host: HostFn = Rc::new(|_, _| {});
    let root = d.path().to_path_buf();
    let (panel, vcx) = open_window(cx, |window, cx| {
        LauncherPanel::new(ctx(&root), model.clone(), host, window, cx)
    });
    let project = other.path().to_path_buf();
    vcx.update(|_, cx| {
        model.update(cx, |m, cx| {
            m.request_panel(
                PanelRequest {
                    project: project.clone(),
                    form: true,
                },
                cx,
            )
        })
    });
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        let p = panel.read(cx);
        assert_eq!(p.root_for_test(), Some(project.as_path()));
        assert!(p.form_open_for_test());
    });
}
