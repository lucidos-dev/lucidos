use super::{CcMenuOption, CODEX_PERSISTENT};
use crate::llm::model_registry::{ModelRegistry, ModelRouting, ProviderKind};
use crate::llm::reasoning::supported_efforts;

impl CcMenuOption {
    pub fn named(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            description: String::new(),
            resolved_model: None,
            moving_alias: false,
            supported_models: None,
            context_window: None,
            reasoning_efforts: None,
            default_effort: None,
        }
    }

    pub fn with_efforts(mut self, efforts: &[&str]) -> Self {
        self.reasoning_efforts = Some(efforts.iter().map(ToString::to_string).collect());
        self
    }
}

pub fn current_builtin(row: &ModelRouting) -> bool {
    row.is_builtin && row.current()
}

pub fn default_model_option(description: &str) -> CcMenuOption {
    let mut row = CcMenuOption::named("default", "Default");
    row.description = description.into();
    row
}

#[derive(Clone, Copy)]
pub enum ContextWindowSource {
    None,
    Provider,
    ProviderOrFirstRoute,
}

#[derive(Clone, Copy)]
pub struct CuratedMenuPolicy {
    pub leading_option: Option<fn() -> CcMenuOption>,
    pub route_provider: fn(&str, &ModelRouting) -> Option<ProviderKind>,
    pub effort_vocabulary: &'static [&'static str],
    pub context_window: ContextWindowSource,
    pub companion_row: Option<fn(&str, &CcMenuOption) -> Option<CcMenuOption>>,
    pub trailing_aliases: &'static [(&'static str, &'static str)],
    pub restricted_effort_tiers: &'static [&'static str],
    pub additional_model_efforts: &'static [(&'static str, &'static str)],
}

impl CuratedMenuPolicy {
    pub fn row_for_route(
        &self,
        id: &str,
        row: &ModelRouting,
        provider: ProviderKind,
        wire_id: &str,
    ) -> CcMenuOption {
        let mut option = CcMenuOption::named(id, &row.label);
        let provider_efforts = supported_efforts(provider, wire_id);
        let tiers: Vec<_> = provider_efforts
            .iter()
            .copied()
            .chain(
                self.additional_model_efforts
                    .iter()
                    .filter_map(|&(model, tier)| {
                        (model == id && !provider_efforts.contains(&tier)).then_some(tier)
                    }),
            )
            .filter(|tier| self.effort_vocabulary.contains(tier))
            .collect();
        option.default_effort = row
            .default_effort
            .filter(|e| tiers.contains(e))
            .map(str::to_string);
        option.context_window = match self.context_window {
            ContextWindowSource::None => None,
            ContextWindowSource::Provider => row
                .routes
                .iter()
                .find(|r| r.provider == provider)
                .and_then(|r| r.context_window),
            ContextWindowSource::ProviderOrFirstRoute => row
                .routes
                .iter()
                .find(|r| r.provider == provider)
                .or_else(|| row.routes.first())
                .and_then(|r| r.context_window),
        };
        option.with_efforts(&tiers)
    }

    pub fn row_for(&self, id: &str, row: &ModelRouting) -> Option<CcMenuOption> {
        let provider = (self.route_provider)(id, row)?;
        Some(self.row_for_route(id, row, provider, id))
    }

    pub fn pinned_option_with(
        &self,
        registry: &ModelRegistry,
        id: &str,
        view: fn(&ModelRouting) -> &ModelRouting,
        resolve: impl Fn(&str, &ModelRouting) -> Option<(ProviderKind, String)>,
    ) -> Option<CcMenuOption> {
        let rows = registry.read().unwrap_or_else(|err| err.into_inner());
        let row = view(rows.get(id)?);
        row.is_builtin
            .then(|| {
                let (provider, wire_id) = resolve(id, row)?;
                Some(self.row_for_route(id, row, provider, &wire_id))
            })
            .flatten()
    }

    pub fn pinned_option(&self, registry: &ModelRegistry, id: &str) -> Option<CcMenuOption> {
        self.pinned_option_with(registry, id, ModelRouting::native, |id, row| {
            (self.route_provider)(id, row).map(|provider| (provider, id.to_string()))
        })
    }

    pub fn curated_options_with(
        &self,
        registry: &ModelRegistry,
        view: fn(&ModelRouting) -> &ModelRouting,
        resolve: impl Fn(&str, &ModelRouting) -> Option<(ProviderKind, String)>,
    ) -> Vec<CcMenuOption> {
        let mut options = Vec::new();
        if let Some(leading) = self.leading_option {
            options.push(leading());
        }
        let rows = registry.read().unwrap_or_else(|err| err.into_inner());
        let mut current: Vec<_> = rows
            .iter()
            .filter(|(_, row)| current_builtin(row))
            .map(|(id, row)| (id, view(row)))
            .collect();
        current.sort_unstable_by_key(|(id, row)| (row.sort_order, *id));
        for (id, row) in current {
            if let Some((provider, wire_id)) = resolve(id, row) {
                let option = self.row_for_route(id, row, provider, &wire_id);
                let companion = self.companion_row.and_then(|f| f(id, &option));
                options.push(option);
                if let Some(companion) = companion {
                    options.push(companion);
                }
            }
        }
        options.extend(self.trailing_aliases.iter().map(|&(id, label)| {
            let mut alias = CcMenuOption::named(id, label);
            alias.moving_alias = true;
            alias
        }));
        options
    }

    pub fn curated_options(&self, registry: &ModelRegistry) -> Vec<CcMenuOption> {
        self.curated_options_with(registry, ModelRouting::native, |id, row| {
            (self.route_provider)(id, row).map(|provider| (provider, id.to_string()))
        })
    }

    pub fn effort_options(&self, models: &[CcMenuOption]) -> Vec<CcMenuOption> {
        effort_options_from_vocabulary(self.effort_vocabulary, self.restricted_effort_tiers, models)
    }
}

pub fn effort_options_from_vocabulary(
    vocabulary: &[&str],
    restricted_tiers: &[&str],
    models: &[CcMenuOption],
) -> Vec<CcMenuOption> {
    vocabulary
        .iter()
        .map(|&tier| {
            let (label, detail) = match tier {
                "low" => ("Low", "Minimal thinking · Fastest responses"),
                "medium" => ("Medium", "Balanced thinking · Everyday work"),
                "high" => ("High", "Deep thinking · Most thorough"),
                "xhigh" => ("Extra High", "Extra deep thinking · Higher than High"),
                "max" => ("Max", "Maximum thinking · Hardest problems"),
                CODEX_PERSISTENT => (
                    "Persistent",
                    "Long-running persistent reasoning · GPT-6.3 Astra",
                ),
                _ => (tier, ""),
            };
            let mut effort = CcMenuOption::named(tier, label);
            effort.description = detail.into();
            if restricted_tiers.contains(&tier) {
                effort.supported_models = Some(
                    models
                        .iter()
                        .filter(|row| {
                            row.reasoning_efforts
                                .as_ref()
                                .is_some_and(|tiers| tiers.iter().any(|e| e == tier))
                        })
                        .map(|row| row.value.clone())
                        .collect(),
                );
            }
            effort
        })
        .collect()
}
