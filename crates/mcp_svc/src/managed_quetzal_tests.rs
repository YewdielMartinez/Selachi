//! The managed Quetzal server: detection, registration and what the chat's note relies on. Every
//! folder is temporary.

use serde_json::{Value, json};

use crate::managed::{
    QUETZAL_DISPLAY_NAME, quetzal_exe, quetzal_registered, register_dronte, register_managed,
    unregister_managed,
};
use crate::{Agent, DiscoveryPaths, ManagedKind, ManagedServer, Transport, discover};

fn installed(local: &std::path::Path) -> std::path::PathBuf {
    let exe = local.join("Programs").join("Quetzal").join("quetzal.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "fake").unwrap();
    exe
}

#[test]
fn quetzal_shows_off_by_default_and_hides_when_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("Local");
    let paths = |custom: Option<std::path::PathBuf>| {
        DiscoveryPaths::new(Some(tmp.path().join("home")), None)
            .with_dronte(None, false, Some(local.clone()))
            .with_quetzal(custom, false)
    };
    assert!(quetzal_exe(None, Some(&local)).is_none());
    assert!(
        discover(&paths(None))
            .iter()
            .all(|s| s.name != QUETZAL_DISPLAY_NAME)
    );
    let exe = installed(&local);
    let servers = discover(&paths(None));
    let quetzal = servers
        .iter()
        .find(|s| s.name == QUETZAL_DISPLAY_NAME)
        .expect("Quetzal entry");
    assert_eq!(
        quetzal.managed,
        Some(ManagedServer {
            kind: ManagedKind::Quetzal,
            enabled: false
        })
    );
    assert_eq!(
        quetzal.transport,
        Transport::Stdio {
            command: exe.display().to_string(),
            args: vec!["--mcp".into()]
        }
    );
    // «Ruta de Quetzal» wins over the installer folder.
    let custom = tmp.path().join("quetzal.exe");
    std::fs::write(&custom, "fake").unwrap();
    assert_eq!(quetzal_exe(Some(&custom), Some(&local)), Some(custom));
}

#[test]
fn registering_quetzal_leaves_dronte_and_the_rest_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
    std::fs::create_dir_all(home.join(".gemini")).unwrap();
    std::fs::write(home.join(".claude.json"), r#"{"otra":1}"#).unwrap();
    std::fs::write(home.join(".codex").join("config.toml"), "model = \"o3\"\n").unwrap();
    std::fs::write(
        home.join(".config").join("opencode").join("opencode.json"),
        "{}",
    )
    .unwrap();
    std::fs::write(home.join(".gemini").join("settings.json"), "{}").unwrap();
    let agents = [Agent::ClaudeCode, Agent::Codex, Agent::Opencode, Agent::Gemini];
    let exe = installed(&tmp.path().join("Local"));
    for agent in agents {
        assert!(!quetzal_registered(&home, agent, None), "{agent:?}");
    }

    register_dronte(&home, None, &exe).unwrap();
    let report = register_managed(ManagedKind::Quetzal, &home, None, &exe).unwrap();
    assert_eq!(report.files.len(), 4);
    for agent in agents {
        assert!(quetzal_registered(&home, agent, None), "{agent:?}");
    }
    // Another Claude account reads its own file.
    let account = tmp.path().join("cuenta");
    assert!(!quetzal_registered(&home, Agent::ClaudeCode, Some(&account)));
    let codex = std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
    assert!(codex.contains("env_vars = [\"QUETZAL_SESSION_ID\"]"), "{codex}");
    assert!(codex.contains("[mcp_servers.dronte]"));

    unregister_managed(ManagedKind::Quetzal, &home, None).unwrap();
    for agent in agents {
        assert!(!quetzal_registered(&home, agent, None), "{agent:?}");
    }
    let claude: Value =
        serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap()).unwrap();
    assert!(claude["mcpServers"].get("dronte").is_some());
    assert_eq!(claude["otra"], json!(1));
    let codex = std::fs::read_to_string(home.join(".codex").join("config.toml")).unwrap();
    assert!(codex.contains("[mcp_servers.dronte]") && !codex.contains("QUETZAL_SESSION_ID"));
}
