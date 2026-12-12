use super::intelligence_rungs::strip_version_pin;

/// All reasoning effort levels accepted across coding-agent backends, used by
/// generic schema declarations that do not depend on a specific agent driver.
pub const ALL_CODING_AGENT_EFFORTS: &[&str] = crate::llm::reasoning::CODING_AGENT_EFFORTS;

/// INVARIANT: The account profile a thread is bound to: its *account pin*.
///
/// Some coding-agent CLIs treat an unset config-directory variable as a
/// different profile from one set to the default path. The two read separate
/// keychain entries and config files, so only one holds the user's login. A
/// pinned spawn therefore replays exactly what turn 1 ran with.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AccountPin {
    DefaultConfigDir { dir: String },
    ExplicitConfigDir { dir: String },
}

impl AccountPin {
    pub fn for_first_session(live: Option<String>, default_dir: Option<String>) -> Option<Self> {
        match live {
            Some(dir) => Some(Self::ExplicitConfigDir { dir }),
            None => default_dir.map(|dir| Self::DefaultConfigDir { dir }),
        }
    }

    /// INVARIANT: Resolve a recorded pin.
    ///
    /// `explicit` is `None` on rows written before the engine recorded it.
    /// Those rows stored `default_dir` for an unset variable too, so that one
    /// path is ambiguous. It counts as explicit only while the live env still
    /// sets exactly that path. Any other path can only have come from the
    /// variable.
    pub fn from_recorded(
        dir: String,
        explicit: Option<bool>,
        live: Option<&str>,
        default_dir: Option<&str>,
    ) -> Self {
        let explicit = explicit
            .unwrap_or_else(|| Some(dir.as_str()) != default_dir || live == Some(dir.as_str()));
        if explicit {
            Self::ExplicitConfigDir { dir }
        } else {
            Self::DefaultConfigDir { dir }
        }
    }

    pub fn dir(&self) -> &str {
        match self {
            Self::DefaultConfigDir { dir } | Self::ExplicitConfigDir { dir } => dir,
        }
    }

    pub fn is_explicit(&self) -> bool {
        matches!(self, Self::ExplicitConfigDir { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct CcMenuOption {
    pub value: String,
    #[serde(default)]
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub moving_alias: bool,
    pub label: String,
    pub description: String,
    #[serde(default)]
    pub supported_models: Option<Vec<String>>,
    /// INVARIANT: The window a session on this model actually runs under, in tokens.
    ///
    /// Absent on almost every row, because it is an OVERRIDE of what
    /// `llm::model_registry::context_window_for` infers from the id. Declare it
    /// only where the backend's window differs, and read it through
    /// [`context_window_from_options`].
    ///
    /// The two answers differ because they describe different requests. The
    /// registry describes the one LUCIDOS makes, where 1M mode is gated on our
    /// own `[1m]` suffix. A coding agent makes its own request and picks its
    /// own context mode, so nothing here bounds a prompt the engine packs.
    #[serde(default)]
    pub context_window: Option<usize>,
    #[serde(default)]
    pub reasoning_efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default = "offered_by_default")]
    pub offered: bool,
}

fn offered_by_default() -> bool {
    true
}

#[derive(Debug, serde::Deserialize)]
pub struct MenuOptionsFile {
    pub models: Vec<CcMenuOption>,
    pub reasoning_efforts: Vec<CcMenuOption>,
}

pub fn efforts_for_model(model: &str, efforts: &[CcMenuOption]) -> Vec<String> {
    efforts
        .iter()
        .filter(|e| {
            e.supported_models
                .as_ref()
                .is_none_or(|allowed| allowed.iter().any(|m| m == model))
        })
        .map(|e| e.value.clone())
        .collect()
}

/// INVARIANT: The context window a coding-agent session runs `model` under, when
/// the curated menu declares an override that differs from the model registry.
///
/// The lookup ignores a `@default` version pin while keeping `[1m]` distinct
/// from its bare sibling.
pub fn context_window_from_options(curated: &[CcMenuOption], model: &str) -> Option<usize> {
    let target = strip_version_pin(model);
    curated
        .iter()
        .find(|o| strip_version_pin(&o.value) == target)
        .and_then(|o| o.context_window)
}

/// Validate input whose caller will keep the ID as supplied.
pub fn validate_model_id_against(
    agent_id: &str,
    model: &str,
    options: &[CcMenuOption],
) -> Result<(), String> {
    let model = model.trim();
    if model.is_empty() || offered_row(options, model).is_some() {
        Ok(())
    } else {
        Err(model_not_offered(agent_id, model, options))
    }
}

pub fn validate_model_against(
    agent_id: &str,
    model: Option<&str>,
    options: &[CcMenuOption],
) -> Result<Option<String>, String> {
    let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if offered_row(options, model).is_some() {
        return Ok(Some(model.to_string()));
    }
    let mut exact = options.iter().filter(|row| {
        row.value.eq_ignore_ascii_case(model) || row.label.eq_ignore_ascii_case(model)
    });
    if let Some(row) = exact.next() {
        return if exact.next().is_none() {
            Ok(Some(row.value.clone()))
        } else {
            Err(model_not_offered(agent_id, model, options))
        };
    }
    if model.len() > 1
        && model.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && model.bytes().any(|byte| byte.is_ascii_alphabetic())
    {
        let mut matches = options.iter().filter(|row| {
            [row.value.as_str(), row.label.as_str()]
                .into_iter()
                .flat_map(|text| text.split(|c: char| !c.is_ascii_alphanumeric()))
                .any(|token| token.eq_ignore_ascii_case(model))
        });
        if let Some(row) = matches.next().filter(|_| matches.next().is_none()) {
            return Ok(Some(row.value.clone()));
        }
    }
    Err(model_not_offered(agent_id, model, options))
}

fn model_not_offered(agent_id: &str, model: &str, options: &[CcMenuOption]) -> String {
    let offered = options
        .iter()
        .map(describe_row)
        .collect::<Vec<_>>()
        .join(", ");
    let hint = likely_intended_model(model, options)
        .map(|likely| format!(", which spells that model '{likely}'"))
        .unwrap_or_default();
    format!("model '{model}' is not offered by {agent_id}{hint}. Choose one of: {offered}")
}

pub fn offered_row<'a>(options: &'a [CcMenuOption], model: &str) -> Option<&'a CcMenuOption> {
    options.iter().find(|o| o.value == model).or_else(|| {
        options
            .iter()
            .find(|o| o.resolved_model.as_deref() == Some(model))
    })
}

fn describe_row(option: &CcMenuOption) -> String {
    match option.resolved_model.as_deref() {
        Some(runs) if runs != option.value => format!("{} (runs {runs})", option.value),
        _ => option.value.clone(),
    }
}

/// INVARIANT: The single offered id that is a close misspelling of a rejected `model`,
/// or `None` when no exactly-one candidate is close enough to name.
///
/// Checked two ways, one at a time. First with a `@default` version pin
/// removed, then with a trailing `[1m]` context-window suffix removed. Never
/// both at once, so rows that pin `@default` and `[1m]` stay distinct.
fn likely_intended_model<'a>(model: &str, options: &'a [CcMenuOption]) -> Option<&'a str> {
    unique_match_after(model, options, strip_version_pin).or_else(|| {
        unique_match_after(model, options, |id| {
            id.strip_suffix("[1m]").unwrap_or(id).to_string()
        })
    })
}

fn unique_match_after<'a>(
    model: &str,
    options: &'a [CcMenuOption],
    strip: impl Fn(&str) -> String,
) -> Option<&'a str> {
    let target = strip(model);
    let mut matches = options.iter().filter(|o| strip(&o.value) == target);
    let first = matches.next()?;
    matches.next().is_none().then_some(first.value.as_str())
}

/// INVARIANT: Validate a caller-supplied reasoning effort against a backend's
/// offered models and effort menu.
///
/// When the target model row carries its own `reasoning_efforts` list, that
/// list is authoritative. Otherwise the effort menu (including per-model
/// `supported_models` restrictions) decides, and an absent model is refused for
/// a restricted tier rather than waved through.
pub fn validate_effort_against(
    agent_id: &str,
    model: Option<&str>,
    effort: Option<&str>,
    models: &[CcMenuOption],
    efforts: &[CcMenuOption],
) -> Result<Option<String>, String> {
    let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(None);
    };
    let model = model.map(str::trim).unwrap_or("");
    let row_tiers = offered_row(models, model).and_then(|o| o.reasoning_efforts.clone());
    if let Some(tiers) = row_tiers {
        return effort_within_row_tiers(agent_id, model, effort, &tiers);
    }
    if efforts_for_model(model, efforts)
        .iter()
        .any(|o| o == effort)
    {
        return Ok(Some(effort.to_string()));
    }
    let Some(row) = efforts.iter().find(|o| o.value == effort) else {
        let offered = efforts
            .iter()
            .map(|o| o.value.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "reasoning_effort '{}' is not offered by {}. Choose one of: {}",
            effort, agent_id, offered
        ));
    };
    let Some(runs_on) = row.supported_models.as_ref() else {
        return Ok(Some(effort.to_string()));
    };
    Err(format!(
        "reasoning_effort '{}' runs only on these {} models: {}. Pass one as `model`; \
         on any other the backend drops the tier and runs at its own default.",
        effort,
        agent_id,
        runs_on.join(", ")
    ))
}

pub fn effort_within_row_tiers(
    agent_id: &str,
    model: &str,
    effort: &str,
    tiers: &[String],
) -> Result<Option<String>, String> {
    if tiers.iter().any(|t| t == effort) {
        return Ok(Some(effort.to_string()));
    }
    let offered = if tiers.is_empty() {
        "none".to_string()
    } else {
        tiers.join(", ")
    };
    Err(format!(
        "reasoning_effort '{effort}' is not offered for model '{model}' by {agent_id}. \
         It offers: {offered}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(value: &str, label: &str) -> CcMenuOption {
        CcMenuOption {
            value: value.to_string(),
            resolved_model: None,
            moving_alias: false,
            label: label.to_string(),
            description: String::new(),
            supported_models: None,
            context_window: None,
            reasoning_efforts: None,
            default_effort: None,
            offered: true,
        }
    }

    #[test]
    fn callers_that_keep_the_input_require_a_model_id() {
        let options = [row("alpha-4-neon", "Alpha 4 Neon")];
        assert!(validate_model_id_against("test-agent", "neon", &options).is_err());
        assert!(validate_model_id_against("test-agent", "alpha-4-neon", &options).is_ok());
    }

    #[test]
    fn shorthand_resolves_to_one_canonical_picker_value() {
        let options = [
            row("alpha-4-neon", "Alpha 4 Neon"),
            row("alpha-4-carbon", "Alpha 4 Carbon"),
        ];
        for (shorthand, expected) in [
            (" neon ", "alpha-4-neon"),
            ("Alpha 4 NEON", "alpha-4-neon"),
            ("CARBON", "alpha-4-carbon"),
        ] {
            assert_eq!(
                validate_model_against("test-agent", Some(shorthand), &options),
                Ok(Some(expected.to_string())),
            );
        }
        for rejected in ["alpha", "alpha-4", "unknown-9", "x", "7"] {
            let error = validate_model_against("test-agent", Some(rejected), &options)
                .expect_err("ambiguous and unknown names must fail");
            assert!(error.contains(&format!("model '{rejected}' is not offered by test-agent")));
        }
    }

    #[test]
    fn exact_picker_matches_take_precedence_over_tokens() {
        let aliased_picker = [
            row("model-a", "Flagship"),
            row("model-a[1m]", "Flagship (1M)"),
        ];
        assert_eq!(
            validate_model_against("test-agent", Some("FLAGSHIP"), &aliased_picker),
            Ok(Some("model-a".into())),
        );
    }
}
