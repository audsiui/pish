//! Default user-editable files written on first run / setup.

pub const PRESET_DEFAULT: &str = include_str!("../templates/presets/default.json");
pub const AGENTS: &str = include_str!("../templates/AGENTS.md");
pub const SKILL: &str = include_str!("../templates/skills/pish-guide/SKILL.md");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_templates_are_sane() {
        assert!(AGENTS.contains("Project instructions"));
        assert!(SKILL.starts_with("---\nname: pish-guide\n"));
        assert!(SKILL.contains("## 配置文件"));
        let front = crate::tools::skills::parse_frontmatter(SKILL);
        assert_eq!(front.name.as_deref(), Some("pish-guide"));
        assert!(front.description.unwrap_or_default().contains("pish"));

        let preset = crate::preset::Preset::parse(crate::preset::DEFAULT_NAME, PRESET_DEFAULT)
            .expect("shipped default preset must be valid");
        assert!(preset.messages.len() >= 2);
        assert_eq!(preset.messages[0].role, "user");
        assert_eq!(preset.messages.last().unwrap().role, "assistant");
    }
}
