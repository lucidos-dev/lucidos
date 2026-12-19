use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WidgetSize {
    Small,
    Medium,
    Tall,
    Large,
    Xl,
}

impl WidgetSize {
    /// INVARIANT: Smallest first, the order the fallback walks.
    pub const ALL: [Self; 5] = [Self::Small, Self::Medium, Self::Tall, Self::Large, Self::Xl];

    /// INVARIANT: What a widget that declares no sizes supports: small, medium and
    /// large, medium first because `default_of` starts a tile at the first.
    /// Tall and XL are opt-in.
    pub const UNDECLARED: [Self; 3] = [Self::Medium, Self::Small, Self::Large];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Tall => "tall",
            Self::Large => "large",
            Self::Xl => "xl",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|size| size.as_str() == name)
    }

    pub fn choices() -> String {
        let names = Self::ALL.map(Self::as_str);
        let (last, rest) = names.split_last().expect("ALL is not empty");
        format!("{} or {last}", rest.join(", "))
    }

    pub fn default_of(declared: &[Self]) -> Self {
        declared.first().copied().unwrap_or(Self::UNDECLARED[0])
    }

    pub fn fit(self, declared: &[Self]) -> Self {
        if declared.contains(&self) {
            return self;
        }
        let smaller = declared.iter().filter(|s| **s < self).max();
        let larger = declared.iter().filter(|s| **s > self).min();
        smaller.or(larger).copied().unwrap_or(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TileSize {
    Quarter,
    Small,
    Medium,
    Tall,
    Large,
    Xl,
}

impl TileSize {
    pub const ALL: [Self; 6] = [
        Self::Quarter,
        Self::Small,
        Self::Medium,
        Self::Tall,
        Self::Large,
        Self::Xl,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quarter => "quarter",
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Tall => "tall",
            Self::Large => "large",
            Self::Xl => "xl",
        }
    }

    pub fn widget_size(self) -> Option<WidgetSize> {
        match self {
            Self::Quarter => None,
            Self::Small => Some(WidgetSize::Small),
            Self::Medium => Some(WidgetSize::Medium),
            Self::Tall => Some(WidgetSize::Tall),
            Self::Large => Some(WidgetSize::Large),
            Self::Xl => Some(WidgetSize::Xl),
        }
    }
}

impl From<WidgetSize> for TileSize {
    fn from(size: WidgetSize) -> Self {
        match size {
            WidgetSize::Small => Self::Small,
            WidgetSize::Medium => Self::Medium,
            WidgetSize::Tall => Self::Tall,
            WidgetSize::Large => Self::Large,
            WidgetSize::Xl => Self::Xl,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppKind {
    #[default]
    App,
    Widget,
}

impl AppKind {
    /// INVARIANT: An unrecognised value lists the app as an app rather than failing the
    /// manifest. Hiding a folder on a typo would lose it; the audit reports it.
    pub fn from_manifest(app_id: &str, value: Option<&str>) -> Self {
        match value {
            None | Some("app") => Self::App,
            Some("widget") => Self::Widget,
            Some(other) => {
                crate::warn_legacy!(
                    "[Apps] {}: unrecognised manifest kind {:?}, listing it as an app",
                    app_id,
                    other
                );
                Self::App
            }
        }
    }

    pub fn manifest_value(self) -> Option<String> {
        match self {
            Self::App => None,
            Self::Widget => Some("widget".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WidgetOrigin {
    Thread { origin_thread_id: uuid::Uuid },
    Plugin { origin_plugin_id: String },
}

impl WidgetOrigin {
    pub fn thread(&self) -> Option<uuid::Uuid> {
        match self {
            Self::Thread { origin_thread_id } => Some(*origin_thread_id),
            Self::Plugin { .. } => None,
        }
    }

    pub fn plugin(&self) -> Option<&str> {
        match self {
            Self::Thread { .. } => None,
            Self::Plugin { origin_plugin_id } => Some(origin_plugin_id),
        }
    }
}

pub const APP_ICON_DEFAULT_PATH: &str = "assets/icon.svg";
