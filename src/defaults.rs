//! Default user-editable files written on first run / setup.

pub const SOUL: &str = include_str!("../templates/SOUL.md");
pub const AGENTS: &str = include_str!("../templates/AGENTS.md");
pub const SKILL: &str = include_str!("../templates/skills/pish-guide/SKILL.md");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_templates_are_sane() {
        assert!(SOUL.contains("pish"));
        assert!(!SOUL.contains("Hermes"));
        assert!(SOUL.contains("Reply in the same language as the user."));
        assert!(AGENTS.contains("Project instructions"));
        assert!(SKILL.starts_with("---\nname: pish-guide\n"));
        assert!(SKILL.contains("## 配置文件"));
        let front = crate::tools::skills::parse_frontmatter(SKILL);
        assert_eq!(front.name.as_deref(), Some("pish-guide"));
        assert!(front.description.unwrap_or_default().contains("pish"));
    }
}
