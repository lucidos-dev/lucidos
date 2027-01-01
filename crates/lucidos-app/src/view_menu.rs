use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::menu::MenuItem;
use tauri::{Emitter, Manager};

use crate::app_window;

pub(crate) const VIEW_MENU_ITEM_CLICKED_EVENT: &str = "view-menu-item-clicked";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ViewMenuPane {
    ThreadDrawer,
    ThreadPane,
    ContentPane,
    Dashboard,
}

impl ViewMenuPane {
    pub(crate) const ALL: [Self; 4] = [
        Self::ThreadDrawer,
        Self::ThreadPane,
        Self::ContentPane,
        Self::Dashboard,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::ThreadDrawer => "thread-drawer",
            Self::ThreadPane => "thread-pane",
            Self::ContentPane => "content-pane",
            Self::Dashboard => "dashboard",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::ThreadDrawer => "Thread Drawer",
            Self::ThreadPane => "Thread Pane",
            Self::ContentPane => "Content Pane",
            Self::Dashboard => "Dashboard",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pane| pane.id() == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ViewMenuAction {
    Show,
    Focus,
    Hide,
}

impl ViewMenuAction {
    #[cfg(test)]
    const ALL: [Self; 3] = [Self::Show, Self::Focus, Self::Hide];

    #[cfg(test)]
    fn id(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Focus => "focus",
            Self::Hide => "hide",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Show => "Show",
            Self::Focus => "Focus",
            Self::Hide => "Hide",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewMenuItemState {
    pane: ViewMenuPane,
    shown: bool,
    #[serde(default)]
    action: Option<ViewMenuAction>,
    enabled: bool,
    accelerator: Option<String>,
}

impl ViewMenuItemState {
    fn resolved_action(&self) -> ViewMenuAction {
        self.action.unwrap_or(if self.shown {
            ViewMenuAction::Hide
        } else {
            ViewMenuAction::Show
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Rendered {
    text: String,
    enabled: bool,
    accelerator: Option<String>,
}

fn render(pane: ViewMenuPane, pushed: Option<&[ViewMenuItemState]>) -> Rendered {
    let state = pushed.and_then(|items| items.iter().find(|item| item.pane == pane));
    let verb = state
        .map_or(ViewMenuAction::Show, ViewMenuItemState::resolved_action)
        .verb();
    Rendered {
        text: format!("{verb} {}", pane.title()),
        enabled: state.is_some_and(|s| s.enabled),
        accelerator: state.and_then(|s| s.accelerator.clone()),
    }
}

#[derive(Default)]
pub(crate) struct ViewMenu {
    items: OnceLock<Vec<MenuItem<tauri::Wry>>>,
    pushed: Mutex<BTreeMap<String, Vec<ViewMenuItemState>>>,
}

#[cfg(target_os = "macos")]
pub(crate) fn build_items(app: &tauri::App) -> tauri::Result<Vec<MenuItem<tauri::Wry>>> {
    let items = ViewMenuPane::ALL
        .into_iter()
        .map(|pane| {
            let rendered = render(pane, None);
            MenuItem::with_id(app, pane.id(), rendered.text, false, None::<&str>)
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let _ = app.state::<ViewMenu>().items.set(items.clone());
    Ok(items)
}

pub(crate) fn apply_for(app: &tauri::AppHandle, label: &str) {
    let view_menu = app.state::<ViewMenu>();
    let Some(items) = view_menu.items.get() else {
        return;
    };
    let pushed = view_menu.pushed.lock().unwrap();
    let pushed = pushed.get(label).map(Vec::as_slice);
    for (pane, item) in ViewMenuPane::ALL.into_iter().zip(items) {
        let rendered = render(pane, pushed);
        let applied = item
            .set_text(&rendered.text)
            .and_then(|()| item.set_enabled(rendered.enabled))
            .and_then(|()| item.set_accelerator(rendered.accelerator.as_deref()));
        if let Err(e) = applied {
            eprintln!("[Tauri] View menu item {}: {e}", pane.id());
        }
    }
}

pub(crate) fn forget(app: &tauri::AppHandle, label: &str) {
    app.state::<ViewMenu>().pushed.lock().unwrap().remove(label);
}

pub(crate) fn route_click(app: &tauri::AppHandle, pane: ViewMenuPane) {
    if let Some(webview) = app_window::source_webview(app) {
        let _ = app.emit_to(webview.label(), VIEW_MENU_ITEM_CLICKED_EVENT, pane);
    }
}

#[tauri::command]
pub(crate) fn set_view_menu_state(window: tauri::Window, items: Vec<ViewMenuItemState>) {
    let app = window.app_handle();
    let label = window.label();
    app.state::<ViewMenu>()
        .pushed
        .lock()
        .unwrap()
        .insert(label.to_string(), items);
    if app_window::source_webview(app).is_some_and(|webview| webview.label() == label) {
        apply_for(app, label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pane: ViewMenuPane, action: ViewMenuAction, enabled: bool) -> ViewMenuItemState {
        ViewMenuItemState {
            pane,
            shown: action != ViewMenuAction::Show,
            action: Some(action),
            enabled,
            accelerator: None,
        }
    }

    #[test]
    fn each_action_renders_its_verb() {
        let pushed = [
            state(ViewMenuPane::ThreadDrawer, ViewMenuAction::Focus, true),
            state(ViewMenuPane::ThreadPane, ViewMenuAction::Hide, true),
            state(ViewMenuPane::Dashboard, ViewMenuAction::Show, true),
        ];
        assert_eq!(
            render(ViewMenuPane::ThreadDrawer, Some(&pushed)).text,
            "Focus Thread Drawer"
        );
        assert_eq!(
            render(ViewMenuPane::ThreadPane, Some(&pushed)).text,
            "Hide Thread Pane"
        );
        assert_eq!(
            render(ViewMenuPane::Dashboard, Some(&pushed)).text,
            "Show Dashboard"
        );
    }

    #[test]
    fn a_window_that_pushed_nothing_gets_disabled_show_items() {
        for pane in ViewMenuPane::ALL {
            let rendered = render(pane, None);
            assert!(rendered.text.starts_with("Show "), "{pane:?}");
            assert!(!rendered.enabled, "{pane:?}");
            assert_eq!(rendered.accelerator, None, "{pane:?}");
        }
    }

    #[test]
    fn render_carries_the_enabled_flag_and_the_accelerator() {
        let mut drawer = state(ViewMenuPane::ThreadDrawer, ViewMenuAction::Show, false);
        drawer.accelerator = Some("Ctrl+Shift+1".to_string());
        let rendered = render(ViewMenuPane::ThreadDrawer, Some(&[drawer]));
        assert_eq!(
            rendered,
            Rendered {
                text: "Show Thread Drawer".to_string(),
                enabled: false,
                accelerator: Some("Ctrl+Shift+1".to_string()),
            }
        );
    }

    #[test]
    fn every_pane_id_round_trips_and_matches_its_serde_id() {
        for pane in ViewMenuPane::ALL {
            assert_eq!(ViewMenuPane::from_id(pane.id()), Some(pane));
            assert_eq!(
                serde_json::to_value(pane).unwrap(),
                serde_json::Value::String(pane.id().to_string())
            );
        }
        assert_eq!(ViewMenuPane::from_id("quit_lucidos"), None);
    }

    #[test]
    fn every_action_id_matches_its_serde_id() {
        for action in ViewMenuAction::ALL {
            assert_eq!(
                serde_json::to_value(action).unwrap(),
                serde_json::Value::String(action.id().to_string())
            );
        }
    }

    #[test]
    fn the_page_payload_deserializes() {
        let items: Vec<ViewMenuItemState> = serde_json::from_str(
            r#"[{"pane":"content-pane","shown":true,"action":"focus","enabled":true,"accelerator":"Ctrl+Shift+3"},
                {"pane":"dashboard","shown":false,"action":"show","enabled":false,"accelerator":null}]"#,
        )
        .unwrap();
        assert_eq!(
            render(ViewMenuPane::ContentPane, Some(&items)),
            Rendered {
                text: "Focus Content Pane".to_string(),
                enabled: true,
                accelerator: Some("Ctrl+Shift+3".to_string()),
            }
        );
        assert!(!render(ViewMenuPane::Dashboard, Some(&items)).enabled);
    }

    #[test]
    fn a_legacy_payload_without_action_falls_back_to_shown() {
        let items: Vec<ViewMenuItemState> = serde_json::from_str(
            r#"[{"pane":"thread-drawer","shown":true,"enabled":true,"accelerator":"Ctrl+Shift+1"},
                {"pane":"dashboard","shown":false,"enabled":true,"accelerator":null}]"#,
        )
        .unwrap();
        assert_eq!(
            render(ViewMenuPane::ThreadDrawer, Some(&items)).text,
            "Hide Thread Drawer"
        );
        assert_eq!(
            render(ViewMenuPane::Dashboard, Some(&items)).text,
            "Show Dashboard"
        );
    }

    #[test]
    fn the_typescript_mirror_matches() {
        let ts =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/utils/tauri.ts"))
                .expect("read src/utils/tauri.ts");
        let event = format!(
            "export const VIEW_MENU_ITEM_CLICKED_EVENT = '{VIEW_MENU_ITEM_CLICKED_EVENT}';"
        );
        assert!(ts.contains(&event), "utils/tauri.ts must carry `{event}`");
        let ids = ViewMenuPane::ALL
            .iter()
            .map(|pane| format!("'{}'", pane.id()))
            .collect::<Vec<_>>()
            .join(", ");
        let panes = format!("export const VIEW_MENU_PANES = [{ids}] as const;");
        assert!(ts.contains(&panes), "utils/tauri.ts must carry `{panes}`");
        let actions = ViewMenuAction::ALL
            .iter()
            .map(|action| format!("'{}'", action.id()))
            .collect::<Vec<_>>()
            .join(" | ");
        let action_type = format!("export type ViewMenuAction = {actions};");
        assert!(
            ts.contains(&action_type),
            "utils/tauri.ts must carry `{action_type}`"
        );
    }
}
