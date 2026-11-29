use super::*;
use crate::core::codegen::{quoted, REGENERATE};

fn client_specs<'a>(
    catalog: &'a [&'static PrefSpec],
) -> impl Iterator<Item = &'static PrefSpec> + 'a {
    catalog
        .iter()
        .copied()
        .filter(|spec| !matches!(spec.access, PrefAccess::Engine { .. }))
}

fn export_name(key: &str) -> String {
    format!("PREF_{}", key.to_ascii_uppercase().replace('-', "_"))
}

fn type_name(value: PrefValue) -> &'static str {
    match value {
        PrefValue::Bool => "flag",
        PrefValue::Number { .. } => "number",
        PrefValue::Enum(_) | PrefValue::DynamicEnum(_) | PrefValue::RegisteredAgent => "enum",
        PrefValue::AgentModel { .. } => "coding-agent-model",
        PrefValue::IanaTimezone
        | PrefValue::Text
        | PrefValue::PublicHttpsUrl
        | PrefValue::Instruction { .. }
        | PrefValue::ThemeId
        | PrefValue::ModelBytes
        | PrefValue::ModelEfforts
        | PrefValue::IntelligenceLadder(_)
        | PrefValue::FontFamily
        | PrefValue::ContextCeiling => "text",
    }
}

pub fn render() -> String {
    render_with_agents(&[], &crate::core::coding_agent::CodingAgent::WIRE_VALUES)
}

pub fn render_with_agents(agent_specs: &[&'static PrefSpec], registered_agents: &[&str]) -> String {
    let merged = merge_catalog(agent_specs).expect("agent preference specs have unique keys");
    let mut out = String::new();
    out.push_str("// AUTO-GENERATED. Do not edit by hand.\n");
    out.push_str(&format!("// Regenerate: {REGENERATE}\n"));
    out.push_str("//\n");
    out.push_str(
        "// Source of truth: CATALOG in crates/lucidos-engine/src/core/preference_catalog.rs.\n",
    );
    out.push_str("// `fallback` is the value an unset preference resolves to, after any\n");
    out.push_str("// inheritance; `null` means it has none.\n\n");
    let flags = |values: &[&str]| {
        values
            .iter()
            .map(|v| quoted(v))
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push_str("/** The spellings a stored switch reads as on, and as off, in lowercase. */\n");
    out.push_str(&format!(
        "export const FLAG_ON_VALUES = [{}] as const;\n",
        flags(FLAG_ON_VALUES)
    ));
    out.push_str(&format!(
        "export const FLAG_OFF_VALUES = [{}] as const;\n\n",
        flags(FLAG_OFF_VALUES)
    ));
    out.push_str(concat!(
        "/** A stored switch as the engine reads it (`prefs::parse_flag`): on, off, or\n",
        " *  null for a spelling it reads as neither. Case-insensitive. */\n",
        "export function parseFlag(raw: string): boolean | null {\n",
        "  const spelled = raw.trim().toLowerCase();\n",
        "  if ((FLAG_ON_VALUES as readonly string[]).includes(spelled)) return true;\n",
        "  if ((FLAG_OFF_VALUES as readonly string[]).includes(spelled)) return false;\n",
        "  return null;\n",
        "}\n\n",
    ));
    out.push_str("// One export per key, so a bundle imports only what it reads.\n\n");
    for spec in client_specs(&merged) {
        out.push_str(&format!("export const {} = {{\n", export_name(spec.key)));
        out.push_str(&format!("  key: {},\n", quoted(spec.key)));
        out.push_str(&format!(
            "  scope: {},\n",
            quoted(match spec.scope {
                PrefScope::Global => "global",
                PrefScope::Device => "device",
            })
        ));
        out.push_str(&format!("  type: {},\n", quoted(type_name(spec.value))));
        let enum_values: Option<&[&str]> = match spec.value {
            PrefValue::Enum(values) => Some(values),
            PrefValue::DynamicEnum(values_fn) => Some(values_fn()),
            PrefValue::RegisteredAgent => Some(registered_agents),
            _ => None,
        };
        if let Some(values) = enum_values {
            let list: Vec<String> = values.iter().map(|v| quoted(v)).collect();
            out.push_str(&format!("  values: [{}],\n", list.join(", ")));
        }
        match spec.value {
            PrefValue::Number { min, max } => {
                out.push_str(&format!("  min: {min},\n  max: {max},\n"));
            }
            PrefValue::Instruction {
                max_chars,
                standard,
            } => {
                out.push_str(&format!(
                    "  maxChars: {max_chars},\n  standard: {},\n",
                    quoted(standard)
                ));
            }
            _ => {}
        }
        match spec.default {
            PrefDefault::Inherits(other) => {
                out.push_str(&format!("  inherits: {},\n", quoted(other.key)));
            }
            PrefDefault::Value(_) | PrefDefault::Unset(_) => {}
        }
        match spec.default_value() {
            Some(value) => out.push_str(&format!("  fallback: {},\n", quoted(value))),
            None => out.push_str("  fallback: null,\n"),
        }
        out.push_str("} as const;\n\n");
    }
    out.push_str("export const PREFERENCE_CATALOG = {\n");
    for spec in client_specs(&merged) {
        out.push_str(&format!(
            "  {}: {},\n",
            quoted(spec.key),
            export_name(spec.key)
        ));
    }
    out.push_str("} as const;\n\n");
    out.push_str("export type PreferenceKey = keyof typeof PREFERENCE_CATALOG;\n\n");
    out.push_str("/** The allowed values of an enum preference, as a union. */\n");
    out.push_str("export type PreferenceValues<K extends PreferenceKey> =\n");
    out.push_str(
        "  (typeof PREFERENCE_CATALOG)[K] extends { values: readonly (infer V)[] } ? V : never;\n",
    );
    out
}
