// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Lantern project links (Help menu, About, CLI, MCP).

use serde_json::{Value, json};

/// The app's slug on GitHub.
pub const APP: &str = "lantern-design";
/// The Lantern app launcher repository.
pub const WEBSITE: &str = "https://github.com/Bluetwinklez/lantern";
/// Lantern Design releases.
pub const APP_PAGE: &str = "https://github.com/Bluetwinklez/lantern-design/releases";
/// Lantern Design's source repository.
pub const GITHUB: &str = "https://github.com/Bluetwinklez/lantern-design";
/// Where to report bugs and request features.
pub const ISSUES: &str = "https://github.com/Bluetwinklez/lantern-design/issues";

/// All links as JSON (the `app.links` command).
pub fn all() -> Value {
    json!({
        "website": WEBSITE,
        "appPage": APP_PAGE,
        "github": GITHUB,
        "issues": ISSUES,
    })
}

/// A link by key (`website`, `appPage`, `github`, `issues`).
pub fn get(key: &str) -> Option<&'static str> {
    Some(match key {
        "website" => WEBSITE,
        "appPage" => APP_PAGE,
        "github" => GITHUB,
        "issues" => ISSUES,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_the_app_slug() {
        assert_eq!(APP_PAGE, format!("{GITHUB}/releases"));
        assert!(GITHUB.ends_with(&format!("/Bluetwinklez/{APP}")));
        assert!(ISSUES.starts_with(GITHUB));
        for k in ["website", "appPage", "github", "issues"] {
            assert!(get(k).is_some_and(|u| u.starts_with("https://")), "{k}");
            assert_eq!(all()[k], get(k).unwrap());
        }
    }
}
