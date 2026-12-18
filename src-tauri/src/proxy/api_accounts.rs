//! Configured model routing for built-in provider pools (Codex, Freepi, Qwen, WorkBuddy).

use std::collections::HashMap;

pub(crate) enum ApiBackend {
    Codex,
    Freepi,
    Qwen,
    Workbuddy,
    Zcode,
}

pub(crate) struct RoutedAccount {
    pub id: String,
    pub name: String,
    pub backend: ApiBackend,
    pub available: bool,
}

impl RoutedAccount {
    pub fn is_codex(&self) -> bool {
        matches!(self.backend, ApiBackend::Codex)
    }

    pub fn is_freepi(&self) -> bool {
        matches!(self.backend, ApiBackend::Freepi)
    }

    pub fn is_qwen(&self) -> bool {
        matches!(self.backend, ApiBackend::Qwen)
    }

    pub fn is_workbuddy(&self) -> bool {
        matches!(self.backend, ApiBackend::Workbuddy)
    }

    pub fn is_zcode(&self) -> bool {
        matches!(self.backend, ApiBackend::Zcode)
    }

    pub fn is_pool_account(&self) -> bool {
        self.is_codex() || self.is_freepi() || self.is_qwen() || self.is_workbuddy() || self.is_zcode()
    }
}

pub(crate) fn mapped_alias<'a>(model: &'a str, mapping: &'a HashMap<String, String>) -> &'a str {
    let model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
    mapping.get(model).map(String::as_str).unwrap_or(model)
}

pub(crate) fn resolve(
    model: &str,
    mapping: &HashMap<String, String>,
) -> Option<(RoutedAccount, String)> {
    let target = mapped_alias(model, mapping);
    if let Some(slug) = crate::modules::qwen_accounts::model_slug(target) {
        return Some((
            RoutedAccount {
                id: "qwen-pool".into(),
                name: "Qwen".into(),
                backend: ApiBackend::Qwen,
                available: crate::modules::qwen_accounts::has_available_accounts(),
            },
            slug.to_string(),
        ));
    }
    if let Some(slug) = crate::modules::codex_accounts::model_slug(target) {
        return Some((
            RoutedAccount {
                id: "codex-pool".into(),
                name: "Codex".into(),
                backend: ApiBackend::Codex,
                available: crate::modules::codex_accounts::has_available_accounts(),
            },
            slug.to_string(),
        ));
    }
    if let Some(slug) = crate::modules::workbuddy_accounts::model_slug(target) {
        return Some((
            RoutedAccount {
                id: "workbuddy-pool".into(),
                name: "WorkBuddy AI".into(),
                backend: ApiBackend::Workbuddy,
                available: crate::modules::workbuddy_accounts::has_available_accounts(),
            },
            slug.to_string(),
        ));
    }
    if let Some(slug) = crate::modules::freepi_accounts::model_slug(target) {
        return Some((
            RoutedAccount {
                id: "freepi-pool".into(),
                name: "Freepi".into(),
                backend: ApiBackend::Freepi,
                available: crate::modules::freepi_accounts::has_available_accounts(),
            },
            slug.to_string(),
        ));
    }
    if let Some(slug) = crate::modules::zcode_accounts::model_slug(target) {
        return Some((
            RoutedAccount {
                id: "zcode-pool".into(),
                name: "ZCode".into(),
                backend: ApiBackend::Zcode,
                available: crate::modules::zcode_accounts::has_available_accounts(),
            },
            slug.to_string(),
        ));
    }
    None
}
