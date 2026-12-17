use std::path::PathBuf;

pub use crate::cli::{MEASURING, MEASURING_HEADING};
pub use crate::clients::PASTE;
use crate::clients::{By, CLIENTS, Folders, Launch, System, with_entry};
pub use crate::prompts::{Argument, PROMPTS, Spec as Prompt};

#[must_use]
pub fn command() -> clap::Command {
    crate::cli::command()
}

#[derive(Debug, Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    pub destructive: bool,
    pub input: serde_json::Value,
}

#[must_use]
pub fn tools() -> Vec<Tool> {
    crate::ui::tool_reference()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub id: &'static str,
    pub name: &'static str,
    pub windows: String,
    pub macos: String,
    pub linux: String,
    pub then: Option<&'static str>,
    pub runs: Option<String>,
    pub entry: Option<String>,
    pub language: &'static str,
}

pub const PROGRAM: &str = "<path to steamgauge>";

/// # Panics
#[must_use]
pub fn clients() -> Vec<Client> {
    let on = |home: &str, config: &str, local: &str, system: System| Folders {
        home: PathBuf::from(home),
        config: PathBuf::from(config),
        local: PathBuf::from(local),
        variable: |_| None,
        program: |_| None,
        system,
    };
    let windows = on(
        "%USERPROFILE%",
        "%APPDATA%",
        "%LOCALAPPDATA%",
        System::Windows,
    );
    let macos = on(
        "~",
        "~/Library/Application Support",
        "~/Library/Application Support",
        System::MacOs,
    );
    let linux = on("~", "~/.config", "~/.local/share", System::Linux);
    let written = |path: PathBuf, separator: char| {
        path.to_string_lossy()
            .replace(['/', '\\'], &separator.to_string())
    };
    let launch = Launch {
        program: PROGRAM.to_owned(),
        args: vec!["mcp".to_owned()],
    };
    CLIENTS
        .iter()
        .map(|client| Client {
            id: client.id,
            name: client.name,
            windows: written((client.file)(&windows), '\\'),
            macos: written((client.file)(&macos), '/'),
            linux: written((client.file)(&linux), '/'),
            then: client.then,
            runs: match client.by {
                By::Running { program, add, .. } => {
                    Some(format!("{program} {} {}", add.join(" "), launch.line()))
                }
                By::Editing => None,
            },
            entry: matches!(client.by, By::Editing).then(|| {
                with_entry(client, "", &launch)
                    .expect("an empty file takes the entry")
                    .trim_end()
                    .to_owned()
            }),
            language: client.format.language.name(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_names_its_own_folder_with_its_own_separator() {
        let zed = clients()
            .into_iter()
            .find(|client| client.id == "zed")
            .unwrap();
        assert_eq!(zed.windows, r"%APPDATA%\Zed\settings.json");
        assert_eq!(zed.macos, "~/.config/zed/settings.json");
        let desktop = clients()
            .into_iter()
            .find(|client| client.id == "claude-desktop")
            .unwrap();
        assert_eq!(
            desktop.macos,
            "~/Library/Application Support/Claude/claude_desktop_config.json"
        );
        assert_eq!(desktop.linux, "~/.config/Claude/claude_desktop_config.json");
    }

    #[test]
    fn each_entry_is_the_file_connect_writes() {
        let entry = |id: &str| {
            clients()
                .into_iter()
                .find(|client| client.id == id)
                .unwrap()
                .entry
                .unwrap()
        };
        let cursor = entry("cursor");
        assert!(cursor.contains("\"mcpServers\""), "{cursor}");
        assert!(cursor.contains("\"steamgauge\""), "{cursor}");
        assert!(cursor.contains("\"<path to steamgauge>\""), "{cursor}");
        assert!(cursor.contains("\"mcp\""), "{cursor}");
        let codex = entry("codex");
        assert!(codex.contains("[mcp_servers.steamgauge]"), "{codex}");
        assert!(
            codex.contains("command = \"<path to steamgauge>\""),
            "{codex}"
        );
        let claude = clients()
            .into_iter()
            .find(|client| client.id == "claude-code")
            .unwrap();
        assert_eq!(claude.entry, None);
        assert_eq!(
            claude.runs.as_deref(),
            Some("claude mcp add --scope user steamgauge -- \"<path to steamgauge>\" mcp")
        );
    }

    #[test]
    fn the_command_line_and_the_tools_are_the_ones_the_program_runs() {
        assert!(
            command()
                .get_subcommands()
                .any(|command| command.get_name() == "connect")
        );
        let tools = tools();
        assert!(tools.iter().any(|tool| tool.name == "connect_client"));
        assert!(tools.iter().all(|tool| !tool.description.is_empty()));
    }
}
