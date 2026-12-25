//! Marks of agents, models and API providers, in the colors of each brand and in both styles of the
//! icon set: `assets/icons/agents-color/<name>.svg` (16 x 16 pixel grid) and
//! `assets/icons/agents-stroke-color/<name>.svg` (24 x 24 line). Unknown names fall back to
//! [`Icon::Agents`], tinted like the rest of the icon set.

use gpui::{AnyElement, Hsla, prelude::*};

use mk_icons::{Icon, IconSet, brand_mark, icon, icon_set};

macro_rules! marks {
    ($($variant:ident => $name:literal,)*) => {
        /// The coding agents, model families and providers Selachi knows a mark for.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum AgentMark {
            $($variant,)*
            /// Anything else: the generic [`Icon::Agents`] mark.
            Unknown,
        }

        impl AgentMark {
            /// Every mark that has its own files.
            pub const ALL: &[AgentMark] = &[$(AgentMark::$variant,)*];

            /// File stem of the svgs, `None` for [`AgentMark::Unknown`].
            pub const fn name(self) -> Option<&'static str> {
                match self {
                    $(Self::$variant => Some($name),)*
                    Self::Unknown => None,
                }
            }
        }
    };
}

marks! {
    // coding agents
    Claude => "claude",
    Codex => "codex",
    Gemini => "gemini",
    OpenCode => "opencode",
    Cursor => "cursor",
    Copilot => "copilot",
    Windsurf => "windsurf",
    Antigravity => "antigravity",
    Aider => "aider",
    Cline => "cline",
    Roo => "roo",
    Kilo => "kilo",
    Goose => "goose",
    Amp => "amp",
    Droid => "droid",
    Crush => "crush",
    Kiro => "kiro",
    // model families and API providers
    OpenAi => "openai",
    DeepSeek => "deepseek",
    Qwen => "qwen",
    MiniMax => "minimax",
    Meta => "meta",
    Kimi => "kimi",
    Zai => "zai",
    Mistral => "mistral",
    Grok => "grok",
    OpenRouter => "openrouter",
    Higgsfield => "higgsfield",
    Ollama => "ollama",
    HuggingFace => "huggingface",
    Groq => "groq",
    Perplexity => "perplexity",
}

impl AgentMark {
    /// Case-insensitive match on an agent's or provider's name or command: `"claude-code"` and
    /// `"Claude Code"` are Claude, `"opencode"` is OpenCode, `"github-copilot"` is Copilot...
    pub fn from_name(name: &str) -> Self {
        let n = name.trim().to_lowercase();
        let has = |s: &str| n.contains(s);
        // short names count only as whole words: `C:\...\agy\bin\agy.exe acp`
        let word = |s: &str| {
            n.split(|c: char| !c.is_ascii_alphanumeric())
                .any(|w| w == s)
        };
        if has("claude") || word("anthropic") {
            Self::Claude
        } else if has("codex") {
            Self::Codex
        } else if has("gemini") {
            Self::Gemini
        } else if has("opencode") || has("open-code") || has("open code") {
            Self::OpenCode
        } else if has("cursor") {
            Self::Cursor
        } else if has("copilot") {
            Self::Copilot
        } else if has("windsurf") {
            Self::Windsurf
        } else if has("antigravity") || word("agy") {
            Self::Antigravity
        } else if word("aider") {
            Self::Aider
        } else if word("cline") {
            Self::Cline
        } else if word("roo") || word("roocode") {
            Self::Roo
        } else if word("kilo") || word("kilocode") {
            Self::Kilo
        } else if word("goose") {
            Self::Goose
        } else if word("amp") {
            Self::Amp
        } else if word("droid") {
            Self::Droid
        } else if word("crush") {
            Self::Crush
        } else if word("kiro") {
            Self::Kiro
        } else if has("openrouter") {
            Self::OpenRouter
        } else if has("openai") {
            Self::OpenAi
        } else if has("deepseek") {
            Self::DeepSeek
        } else if word("qwen") || word("alibaba") {
            Self::Qwen
        } else if has("minimax") {
            Self::MiniMax
        } else if word("meta") {
            Self::Meta
        } else if word("kimi") || has("moonshot") {
            Self::Kimi
        } else if word("zai") || has("z.ai") || word("zhipu") || word("zhipuai") {
            Self::Zai
        } else if word("mistral") || word("mistralai") {
            Self::Mistral
        } else if word("grok") || word("xai") {
            Self::Grok
        } else if has("higgsfield") {
            Self::Higgsfield
        } else if word("ollama") {
            Self::Ollama
        } else if has("huggingface") {
            Self::HuggingFace
        } else if word("groq") {
            Self::Groq
        } else if word("perplexity") {
            Self::Perplexity
        } else {
            Self::Unknown
        }
    }

    /// The mark of a model id, by its family: `opencode-go/deepseek-v4` is DeepSeek. A family without
    /// a mark takes its provider's, the closest one first.
    pub fn from_model(id: &str) -> Self {
        let id = id.trim().to_lowercase();
        let (providers, model) = id.rsplit_once('/').unwrap_or(("", &id));
        let family = |names: &[&str]| names.iter().any(|n| model.starts_with(n));
        if family(&["claude", "opus", "sonnet", "haiku", "fable"]) {
            Self::Claude
        } else if family(&["gpt", "chatgpt", "codex", "o1", "o3", "o4"]) {
            Self::OpenAi
        } else if family(&["gemini", "gemma"]) {
            Self::Gemini
        } else if family(&["deepseek"]) {
            Self::DeepSeek
        } else if family(&["qwen", "qwq"]) {
            Self::Qwen
        } else if family(&["minimax"]) {
            Self::MiniMax
        } else if family(&["muse", "llama", "meta-"]) {
            Self::Meta
        } else if family(&["kimi", "moonshot"]) {
            Self::Kimi
        } else if family(&["glm"]) {
            Self::Zai
        } else if family(&["mistral", "ministral", "magistral", "codestral", "devstral"]) {
            Self::Mistral
        } else if family(&["grok"]) {
            Self::Grok
        } else if family(&["sonar"]) {
            Self::Perplexity
        } else {
            providers
                .rsplit('/')
                .map(Self::from_name)
                .find(|m| *m != Self::Unknown)
                .unwrap_or(Self::Unknown)
        }
    }

    /// Asset path served by [`crate::Assets`] in the current icon style (the generic agents icon for
    /// `Unknown`).
    pub fn path(self) -> String {
        self.path_in(icon_set())
    }

    /// Like [`AgentMark::path`], in the style of `set`.
    pub fn path_in(self, set: IconSet) -> String {
        match (self.name(), set) {
            (Some(n), IconSet::Pixel) => format!("icons/agents-color/{n}.svg"),
            (Some(n), IconSet::Stroke) => format!("icons/agents-stroke-color/{n}.svg"),
            (None, set) => Icon::Agents.path_in(set).to_string(),
        }
    }
}

/// The mark of `mark` at `size` logical px, in the brand's own colors (`color` tints only the generic
/// icon of an unknown agent).
pub fn agent_icon(mark: AgentMark, size: f32, color: impl Into<Hsla>) -> AnyElement {
    match mark {
        AgentMark::Unknown => icon(Icon::Agents, size, color).into_any_element(),
        _ => brand_mark(mark.path(), size, color),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_map_to_marks() {
        assert_eq!(AgentMark::from_name("claude-code"), AgentMark::Claude);
        assert_eq!(AgentMark::from_name("Claude"), AgentMark::Claude);
        assert_eq!(AgentMark::from_name("opencode"), AgentMark::OpenCode);
        assert_eq!(AgentMark::from_name("OpenCode"), AgentMark::OpenCode);
        assert_eq!(AgentMark::from_name("codex"), AgentMark::Codex);
        assert_eq!(AgentMark::from_name("gemini-cli"), AgentMark::Gemini);
        assert_eq!(AgentMark::from_name("cursor-agent"), AgentMark::Cursor);
        assert_eq!(AgentMark::from_name("GitHub Copilot"), AgentMark::Copilot);
        assert_eq!(AgentMark::from_name("windsurf"), AgentMark::Windsurf);
        assert_eq!(AgentMark::from_name("Antigravity"), AgentMark::Antigravity);
        assert_eq!(AgentMark::from_name("agy"), AgentMark::Antigravity);
        assert_eq!(
            AgentMark::from_name(r#""C:\Users\u\AppData\Local\agy\bin\agy.exe" acp"#),
            AgentMark::Antigravity
        );
        assert_eq!(AgentMark::from_name("magyar"), AgentMark::Unknown);
        assert_eq!(
            AgentMark::from_name("google-antigravity"),
            AgentMark::Antigravity
        );
        assert_eq!(
            AgentMark::Antigravity.path_in(IconSet::Pixel),
            "icons/agents-color/antigravity.svg"
        );
        assert_eq!(AgentMark::from_name("aider"), AgentMark::Aider);
        assert_eq!(AgentMark::from_name("example"), AgentMark::Unknown);
        assert_eq!(AgentMark::from_name("xAI"), AgentMark::Grok);
        assert_eq!(AgentMark::from_name(""), AgentMark::Unknown);
    }

    #[test]
    fn unknown_uses_the_generic_icon() {
        assert_eq!(AgentMark::Unknown.path_in(IconSet::Pixel), Icon::Agents.path());
        assert_eq!(AgentMark::Claude.path_in(IconSet::Pixel), "icons/agents-color/claude.svg");
    }

    #[test]
    fn models_take_the_mark_of_their_family_then_of_their_provider() {
        for (id, mark) in [
            ("claude-opus-5-6", AgentMark::Claude),
            ("gpt-6-sol", AgentMark::OpenAi),
            ("opencode-go/deepseek-v4", AgentMark::DeepSeek),
            ("openrouter/qwen/qwen3-coder", AgentMark::Qwen),
            ("MiniMax-M2", AgentMark::MiniMax),
            ("muse-spark", AgentMark::Meta),
            ("opencode/glm-5.4", AgentMark::Zai),
            ("opencode/big-pickle", AgentMark::OpenCode),
            ("openrouter/someone/new-model", AgentMark::OpenRouter),
            ("new-model", AgentMark::Unknown),
        ] {
            assert_eq!(AgentMark::from_model(id), mark, "{id}");
        }
    }

    #[test]
    fn every_mark_is_embedded_in_both_styles() {
        use gpui::AssetSource;
        for mark in AgentMark::ALL {
            for set in [IconSet::Pixel, IconSet::Stroke] {
                let path = mark.path_in(set);
                assert!(crate::Assets.load(&path).unwrap().is_some(), "{path}");
                assert!(mk_icons::is_color_mark(&path), "{path}");
            }
        }
    }
}
