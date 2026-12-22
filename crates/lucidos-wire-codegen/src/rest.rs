//! Generates TypeScript declarations for pure wire types in `crates/lucidos-wire`.
//!
//! Input layout under `crates/lucidos-wire/src`:
//! - `rest/<family>.rs` (excluding `mod.rs`) ->
//!   `crates/lucidos-app/src/generated/rest/<family>.ts`
//! - `control/*.rs` -> `crates/lucidos-app/src/generated/control.ts`
//!
//! REST/control rules intentionally differ from `thread-event-wire.ts`:
//! - `Option<T>` with `skip_serializing_if` on a `Serialize` type -> `field?: T`
//! - Bare `Option<T>` (including `#[serde(default)]` alone) on a `Serialize`
//!   type -> `field: T | null`
//! - `Option<T>` on a `Deserialize`-only type -> `field?: T | null`
//! - Newtype struct -> inner type alias
//! - `#[serde(flatten)]` -> intersection with the flattened type
//! - `#[serde(untagged)]` enum -> plain union
//! - Hand-written `impl Serialize` or `#[serde(with)]` -> refused unless named
//!   in an override table
//! - Multi-field tuple struct or user generic -> refused by name
//! - Duplicate type name across `crates/lucidos-wire/src` -> refused by name

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::{apply_rename_all, close_union, doc_of, emit_doc, emit_field, serde_attrs, Doc, Field};

const WIRE_SRC_REL: &str = "crates/lucidos-wire/src";
const GENERATED_DIR_REL: &str = "crates/lucidos-app/src/generated";

/// Hand-written `impl Serialize` types allowed to emit an explicit TS spelling.
const CUSTOM_SERIALIZE_OVERRIDES: &[(&str, &str)] = &[];

/// Fields using `#[serde(with = ...)]` / `serialize_with` / `deserialize_with`
/// allowed to emit an explicit TS spelling: `(owner, field_name, ts_type)`.
const FIELD_WITH_OVERRIDES: &[(&str, &str, &str)] = &[];

#[derive(Debug, Clone, Copy)]
struct DeriveFlags {
    serialize: bool,
    deserialize: bool,
}

#[derive(Debug)]
enum RestTypeDef {
    Interface {
        fields: Vec<Field>,
        flattened: Vec<String>,
        doc: Doc,
    },
    Alias {
        ts_type: String,
        doc: Doc,
    },
    StringUnion {
        values: Vec<String>,
        doc: Doc,
    },
    TaggedUnion {
        tag: String,
        variants: Vec<RestTaggedVariant>,
        doc: Doc,
    },
    AdjacentlyTaggedUnion {
        tag: String,
        content: String,
        variants: Vec<RestAdjacentVariant>,
        doc: Doc,
    },
    ExternalUnion {
        variants: Vec<RestExternalVariant>,
        doc: Doc,
    },
    UntaggedUnion {
        members: Vec<String>,
        doc: Doc,
    },
}

#[derive(Debug)]
struct RestTaggedVariant {
    name: String,
    shape: RestVariantShape,
    doc: Doc,
}

#[derive(Debug)]
struct RestAdjacentVariant {
    name: String,
    shape: RestVariantShape,
    doc: Doc,
}

#[derive(Debug)]
struct RestExternalVariant {
    name: String,
    shape: RestVariantShape,
    doc: Doc,
}

#[derive(Debug)]
enum RestVariantShape {
    Unit,
    Named(Vec<Field>, Vec<String>),
    Newtype(String),
}

struct ParsedSourceFile {
    /// Source path relative to `wire_src_dir`, for error messages.
    rel_src: String,
    /// Target TypeScript output path relative to repo root.
    out_rel: String,
    file: syn::File,
}

/// Render every REST and control wire module under `repo_root/crates/lucidos-wire/src`.
pub fn render_wire_crate(
    repo_root: &Path,
    regenerate: &str,
) -> Result<BTreeMap<String, String>, String> {
    let wire_src = repo_root.join(WIRE_SRC_REL);
    if !wire_src.is_dir() {
        return Ok(BTreeMap::new());
    }
    render_wire_src(&wire_src, regenerate)
}

/// Core renderer operating on any `wire_src` directory.
pub(crate) fn render_wire_src(
    wire_src: &Path,
    regenerate: &str,
) -> Result<BTreeMap<String, String>, String> {
    let sources = collect_sources(wire_src)?;
    render_parsed_sources(&sources, regenerate)
}

#[cfg(test)]
pub(crate) fn render_wire_sources(
    files: &[(&str, &str)],
    regenerate: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut sources = Vec::new();
    for (rel_src, body) in files {
        let out_rel = if let Some(rest_file) = rel_src.strip_prefix("rest/") {
            if rest_file == "mod.rs" {
                continue;
            }
            let stem = rest_file.strip_suffix(".rs").unwrap_or(rest_file);
            format!("{GENERATED_DIR_REL}/rest/{stem}.ts")
        } else if rel_src.starts_with("control/") {
            format!("{GENERATED_DIR_REL}/control.ts")
        } else {
            return Err(format!("unexpected wire source path: {rel_src}"));
        };
        let file = syn::parse_file(body).map_err(|e| format!("cannot parse {rel_src}: {e}"))?;
        sources.push(ParsedSourceFile {
            rel_src: (*rel_src).to_string(),
            out_rel,
            file,
        });
    }
    render_parsed_sources(&sources, regenerate)
}

fn render_parsed_sources(
    sources: &[ParsedSourceFile],
    regenerate: &str,
) -> Result<BTreeMap<String, String>, String> {
    if sources.is_empty() {
        return Ok(BTreeMap::new());
    }

    // Pass 1: discover every declared type name and check for duplicates or
    // hand-written `impl Serialize`.
    let mut type_locations: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut hand_serialized: BTreeMap<String, String> = BTreeMap::new();

    for src in sources {
        for item in &src.file.items {
            if is_cfg_test(item_attrs(item)) {
                continue;
            }
            match item {
                syn::Item::Struct(s) if matches!(s.vis, syn::Visibility::Public(_)) => {
                    register_type(&mut type_locations, &s.ident.to_string(), src)?;
                }
                syn::Item::Enum(e) if matches!(e.vis, syn::Visibility::Public(_)) => {
                    register_type(&mut type_locations, &e.ident.to_string(), src)?;
                }
                syn::Item::Type(t) if matches!(t.vis, syn::Visibility::Public(_)) => {
                    register_type(&mut type_locations, &t.ident.to_string(), src)?;
                }
                syn::Item::Impl(imp) => {
                    if let Some(target) = hand_serialize_target(imp) {
                        hand_serialized.insert(target, src.rel_src.clone());
                    }
                }
                _ => {}
            }
        }
    }

    for (name, rel_src) in &hand_serialized {
        if !CUSTOM_SERIALIZE_OVERRIDES.iter().any(|(n, _)| *n == name) {
            return Err(format!(
                "`{name}` in {rel_src} has a hand-written `impl Serialize`; \
                 use `#[derive(Serialize)]` or add `{name}` to CUSTOM_SERIALIZE_OVERRIDES"
            ));
        }
    }

    // Pass 2: group source files by output TS path (e.g., multiple files under
    // `control/` merge into `generated/control.ts`).
    let mut by_output: BTreeMap<String, Vec<&ParsedSourceFile>> = BTreeMap::new();
    for src in sources {
        by_output.entry(src.out_rel.clone()).or_default().push(src);
    }

    let mut rendered = BTreeMap::new();
    for (out_rel, group) in by_output {
        let mut defs: Vec<(String, RestTypeDef)> = Vec::new();
        let mut refs: BTreeSet<String> = BTreeSet::new();
        let mut local_names: BTreeSet<String> = BTreeSet::new();

        for src in &group {
            for item in &src.file.items {
                if is_cfg_test(item_attrs(item)) {
                    continue;
                }
                match item {
                    syn::Item::Struct(s) if matches!(s.vis, syn::Visibility::Public(_)) => {
                        let name = s.ident.to_string();
                        local_names.insert(name.clone());
                        let def = parse_rest_struct(s, &mut refs)?;
                        defs.push((name, def));
                    }
                    syn::Item::Enum(e) if matches!(e.vis, syn::Visibility::Public(_)) => {
                        let name = e.ident.to_string();
                        local_names.insert(name.clone());
                        let def = parse_rest_enum(e, &mut refs)?;
                        defs.push((name, def));
                    }
                    syn::Item::Type(t) if matches!(t.vis, syn::Visibility::Public(_)) => {
                        let name = t.ident.to_string();
                        reject_generics(&name, &t.generics)?;
                        local_names.insert(name.clone());
                        let ts = rest_ts_type(&t.ty, false, &mut refs)
                            .map_err(|e| format!("{name}: {e}"))?;
                        defs.push((
                            name,
                            RestTypeDef::Alias {
                                ts_type: ts,
                                doc: doc_of(&t.attrs),
                            },
                        ));
                    }
                    _ => {}
                }
            }
        }

        if defs.is_empty() {
            continue;
        }

        // Resolve cross-file imports and refuse unknown types by name.
        let mut imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ref_name in &refs {
            if local_names.contains(ref_name) {
                continue;
            }
            let Some((_, target_out_rel)) = type_locations.get(ref_name) else {
                return Err(format!(
                    "`{ref_name}` is referenced in {out_rel} but is not declared in {WIRE_SRC_REL}"
                ));
            };
            let import_spec = relative_ts_import(&out_rel, target_out_rel);
            imports
                .entry(import_spec)
                .or_default()
                .insert(ref_name.clone());
        }

        let source_list: Vec<&str> = group.iter().map(|s| s.rel_src.as_str()).collect();
        let ts = emit_rest_file(&source_list, regenerate, &imports, &defs);
        rendered.insert(out_rel, ts);
    }

    Ok(rendered)
}

fn register_type(
    locations: &mut BTreeMap<String, (String, String)>,
    name: &str,
    src: &ParsedSourceFile,
) -> Result<(), String> {
    if let Some((existing_src, _)) = locations.get(name) {
        return Err(format!(
            "duplicate wire type `{name}` declared in both {existing_src} and {}",
            src.rel_src
        ));
    }
    locations.insert(name.to_string(), (src.rel_src.clone(), src.out_rel.clone()));
    Ok(())
}

fn collect_sources(wire_src: &Path) -> Result<Vec<ParsedSourceFile>, String> {
    let mut out = Vec::new();

    let rest_dir = wire_src.join("rest");
    if rest_dir.is_dir() {
        for path in sorted_rs_files(&rest_dir)? {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("non-utf8 filename: {}", path.display()))?;
            if file_name == "mod.rs" {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| format!("non-utf8 file stem: {}", path.display()))?;
            let rel_src = format!("rest/{file_name}");
            let out_rel = format!("{GENERATED_DIR_REL}/rest/{stem}.ts");
            let file = parse_rs_file(&path)?;
            out.push(ParsedSourceFile {
                rel_src,
                out_rel,
                file,
            });
        }
    }

    let control_dir = wire_src.join("control");
    if control_dir.is_dir() {
        for path in sorted_rs_files(&control_dir)? {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("non-utf8 filename: {}", path.display()))?;
            let rel_src = format!("control/{file_name}");
            let out_rel = format!("{GENERATED_DIR_REL}/control.ts");
            let file = parse_rs_file(&path)?;
            out.push(ParsedSourceFile {
                rel_src,
                out_rel,
                file,
            });
        }
    }

    Ok(out)
}

fn sorted_rs_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry
            .map_err(|e| format!("cannot read dir entry in {}: {e}", dir.display()))?
            .path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn parse_rs_file(path: &Path) -> Result<syn::File, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    syn::parse_file(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Struct(s) => &s.attrs,
        syn::Item::Enum(e) => &e.attrs,
        syn::Item::Type(t) => &t.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Mod(m) => &m.attrs,
        _ => &[],
    }
}

fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut found = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                found = true;
            }
            Ok(())
        });
        found
    })
}

fn hand_serialize_target(imp: &syn::ItemImpl) -> Option<String> {
    let (_, trait_path, _) = imp.trait_.as_ref()?;
    let trait_ident = trait_path.segments.last()?.ident.to_string();
    if trait_ident != "Serialize" {
        return None;
    }
    let syn::Type::Path(tp) = &*imp.self_ty else {
        return None;
    };
    Some(tp.path.segments.last()?.ident.to_string())
}

fn derive_flags(attrs: &[syn::Attribute]) -> DeriveFlags {
    let mut flags = DeriveFlags {
        serialize: false,
        deserialize: false,
    };
    for attr in attrs {
        if !attr.path().is_ident("derive") {
            continue;
        }
        let _ = attr.parse_nested_meta(|meta| {
            if let Some(seg) = meta.path.segments.last() {
                match seg.ident.to_string().as_str() {
                    "Serialize" => flags.serialize = true,
                    "Deserialize" => flags.deserialize = true,
                    _ => {}
                }
            }
            Ok(())
        });
    }
    flags
}

fn reject_generics(name: &str, generics: &syn::Generics) -> Result<(), String> {
    if !generics.params.is_empty() {
        return Err(format!(
            "`{name}` has generic parameters; wire types must be concrete"
        ));
    }
    Ok(())
}

fn parse_rest_struct(
    s: &syn::ItemStruct,
    refs: &mut BTreeSet<String>,
) -> Result<RestTypeDef, String> {
    let name = s.ident.to_string();
    reject_generics(&name, &s.generics)?;
    if let Some((_, ts_override)) = CUSTOM_SERIALIZE_OVERRIDES.iter().find(|(n, _)| *n == name) {
        return Ok(RestTypeDef::Alias {
            ts_type: (*ts_override).to_string(),
            doc: doc_of(&s.attrs),
        });
    }
    let container = serde_attrs(&s.attrs);
    let flags = derive_flags(&s.attrs);
    let doc = doc_of(&s.attrs);

    match &s.fields {
        syn::Fields::Unnamed(unnamed) => {
            if unnamed.unnamed.len() != 1 {
                return Err(format!(
                    "`{name}` is a multi-field tuple struct; use named fields on wire types"
                ));
            }
            let only = unnamed.unnamed.first().unwrap();
            let field_attrs = serde_attrs(&only.attrs);
            if field_attrs.with_attr {
                return Err(format!(
                    "`{name}` uses `#[serde(with)]`; add an override in FIELD_WITH_OVERRIDES or use a plain wire type"
                ));
            }
            let ts = rest_ts_type(&only.ty, false, refs).map_err(|e| format!("{name}: {e}"))?;
            Ok(RestTypeDef::Alias { ts_type: ts, doc })
        }
        syn::Fields::Unit => Ok(RestTypeDef::Alias {
            ts_type: "null".to_string(),
            doc,
        }),
        syn::Fields::Named(named) => {
            let (fields, flattened) = parse_rest_named_fields(
                &name,
                named,
                container.rename_all.as_deref(),
                flags,
                refs,
            )?;
            Ok(RestTypeDef::Interface {
                fields,
                flattened,
                doc,
            })
        }
    }
}

fn parse_rest_named_fields(
    owner: &str,
    named: &syn::FieldsNamed,
    container_rename_all: Option<&str>,
    flags: DeriveFlags,
    refs: &mut BTreeSet<String>,
) -> Result<(Vec<Field>, Vec<String>), String> {
    let mut fields = Vec::new();
    let mut flattened = Vec::new();

    for f in &named.named {
        let attrs = serde_attrs(&f.attrs);
        if attrs.skip {
            continue;
        }
        let ident = f
            .ident
            .as_ref()
            .ok_or_else(|| format!("`{owner}` has an unnamed field"))?
            .to_string();
        let wire_name = match &attrs.rename {
            Some(r) => r.clone(),
            None => apply_rename_all(&ident, container_rename_all)?,
        };

        if attrs.with_attr {
            if let Some((_, _, over)) = FIELD_WITH_OVERRIDES
                .iter()
                .find(|(o, fname, _)| *o == owner && *fname == wire_name)
            {
                fields.push(Field {
                    name: wire_name,
                    ts_type: (*over).to_string(),
                    optional: attrs.skip_serializing_if
                        || (!flags.serialize && flags.deserialize && attrs.has_default),
                    doc: doc_of(&f.attrs),
                });
                continue;
            }
            return Err(format!(
                "`{owner}.{wire_name}` uses `#[serde(with)]`; add an override in FIELD_WITH_OVERRIDES or use a plain wire type"
            ));
        }

        if attrs.flatten {
            let flat_ts = if let Some(inner) = peel_option(&f.ty) {
                let inner_ts = rest_ts_type(inner, false, refs)
                    .map_err(|e| format!("{owner}.{wire_name}: {e}"))?;
                format!("Partial<{inner_ts}>")
            } else {
                rest_ts_type(&f.ty, false, refs).map_err(|e| format!("{owner}.{wire_name}: {e}"))?
            };
            flattened.push(flat_ts);
            continue;
        }

        let (ts_type, optional) = if let Some(inner) = peel_option(&f.ty) {
            let inner_ts = rest_ts_type(inner, false, refs)
                .map_err(|e| format!("{owner}.{wire_name}: {e}"))?;
            if flags.serialize {
                if attrs.skip_serializing_if {
                    (inner_ts, true)
                } else {
                    (format!("{inner_ts} | null"), false)
                }
            } else if flags.deserialize {
                (format!("{inner_ts} | null"), true)
            } else {
                // Default to Serialize rules when neither derive is explicitly present.
                if attrs.skip_serializing_if {
                    (inner_ts, true)
                } else {
                    (format!("{inner_ts} | null"), false)
                }
            }
        } else {
            let ts = rest_ts_type(&f.ty, false, refs)
                .map_err(|e| format!("{owner}.{wire_name}: {e}"))?;
            let opt = if flags.serialize {
                attrs.skip_serializing_if
            } else if flags.deserialize {
                attrs.has_default
            } else {
                attrs.skip_serializing_if
            };
            (ts, opt)
        };

        fields.push(Field {
            name: wire_name,
            ts_type,
            optional,
            doc: doc_of(&f.attrs),
        });
    }

    Ok((fields, flattened))
}

fn parse_rest_enum(e: &syn::ItemEnum, refs: &mut BTreeSet<String>) -> Result<RestTypeDef, String> {
    let name = e.ident.to_string();
    reject_generics(&name, &e.generics)?;
    if let Some((_, ts_override)) = CUSTOM_SERIALIZE_OVERRIDES.iter().find(|(n, _)| *n == name) {
        return Ok(RestTypeDef::Alias {
            ts_type: (*ts_override).to_string(),
            doc: doc_of(&e.attrs),
        });
    }
    let container = serde_attrs(&e.attrs);
    let flags = derive_flags(&e.attrs);
    let rename_all = container.rename_all.as_deref();
    let doc = doc_of(&e.attrs);

    if container.untagged {
        let mut members = Vec::new();
        for v in &e.variants {
            if serde_attrs(&v.attrs).skip {
                continue;
            }
            let owner = format!("{name}::{}", v.ident);
            match &v.fields {
                syn::Fields::Unit => members.push("null".to_string()),
                syn::Fields::Unnamed(u) => {
                    if u.unnamed.len() != 1 {
                        return Err(format!(
                            "`{owner}` is a multi-field tuple variant; use named fields on wire types"
                        ));
                    }
                    let only = u.unnamed.first().unwrap();
                    members.push(
                        rest_ts_type(&only.ty, false, refs)
                            .map_err(|err| format!("{owner}: {err}"))?,
                    );
                }
                syn::Fields::Named(named) => {
                    let v_rename = serde_attrs(&v.attrs).rename_all;
                    let (fields, flattened) = parse_rest_named_fields(
                        &owner,
                        named,
                        v_rename.as_deref().or(rename_all),
                        flags,
                        refs,
                    )?;
                    members.push(inline_object_type(&fields, &flattened));
                }
            }
        }
        return Ok(RestTypeDef::UntaggedUnion { members, doc });
    }

    let all_unit = e
        .variants
        .iter()
        .filter(|v| !serde_attrs(&v.attrs).skip)
        .all(|v| matches!(v.fields, syn::Fields::Unit));

    if all_unit && container.tag.is_none() {
        let mut values = Vec::new();
        for v in &e.variants {
            let attrs = serde_attrs(&v.attrs);
            if attrs.skip {
                continue;
            }
            values.push(match &attrs.rename {
                Some(r) => r.clone(),
                None => apply_rename_all(&v.ident.to_string(), rename_all)?,
            });
        }
        return Ok(RestTypeDef::StringUnion { values, doc });
    }

    let mut parse_shape = |v: &syn::Variant, wire: &str| -> Result<RestVariantShape, String> {
        let owner = format!("{name}::{wire}");
        match &v.fields {
            syn::Fields::Unit => Ok(RestVariantShape::Unit),
            syn::Fields::Unnamed(u) => {
                if u.unnamed.len() != 1 {
                    return Err(format!(
                        "`{owner}` is a multi-field tuple variant; use named fields on wire types"
                    ));
                }
                let only = u.unnamed.first().unwrap();
                let ts =
                    rest_ts_type(&only.ty, false, refs).map_err(|err| format!("{owner}: {err}"))?;
                Ok(RestVariantShape::Newtype(ts))
            }
            syn::Fields::Named(named) => {
                let v_rename = serde_attrs(&v.attrs).rename_all;
                let (fields, flattened) = parse_rest_named_fields(
                    &owner,
                    named,
                    v_rename.as_deref().or(rename_all),
                    flags,
                    refs,
                )?;
                Ok(RestVariantShape::Named(fields, flattened))
            }
        }
    };

    if let Some(tag) = container.tag {
        if let Some(content) = container.content {
            let mut variants = Vec::new();
            for v in &e.variants {
                let attrs = serde_attrs(&v.attrs);
                if attrs.skip {
                    continue;
                }
                let wire = match &attrs.rename {
                    Some(r) => r.clone(),
                    None => apply_rename_all(&v.ident.to_string(), rename_all)?,
                };
                let shape = parse_shape(v, &wire)?;
                variants.push(RestAdjacentVariant {
                    name: wire,
                    shape,
                    doc: doc_of(&v.attrs),
                });
            }
            return Ok(RestTypeDef::AdjacentlyTaggedUnion {
                tag,
                content,
                variants,
                doc,
            });
        }
        let mut variants = Vec::new();
        for v in &e.variants {
            let attrs = serde_attrs(&v.attrs);
            if attrs.skip {
                continue;
            }
            let wire = match &attrs.rename {
                Some(r) => r.clone(),
                None => apply_rename_all(&v.ident.to_string(), rename_all)?,
            };
            let shape = parse_shape(v, &wire)?;
            variants.push(RestTaggedVariant {
                name: wire,
                shape,
                doc: doc_of(&v.attrs),
            });
        }
        return Ok(RestTypeDef::TaggedUnion { tag, variants, doc });
    }

    let mut variants = Vec::new();
    for v in &e.variants {
        let attrs = serde_attrs(&v.attrs);
        if attrs.skip {
            continue;
        }
        let wire = match &attrs.rename {
            Some(r) => r.clone(),
            None => apply_rename_all(&v.ident.to_string(), rename_all)?,
        };
        let shape = parse_shape(v, &wire)?;
        variants.push(RestExternalVariant {
            name: wire,
            shape,
            doc: doc_of(&v.attrs),
        });
    }
    Ok(RestTypeDef::ExternalUnion { variants, doc })
}

fn peel_option(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let seg = path.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    args.args.iter().find_map(|a| match a {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    })
}

fn rest_ts_type(
    ty: &syn::Type,
    in_collection: bool,
    refs: &mut BTreeSet<String>,
) -> Result<String, String> {
    let syn::Type::Path(path) = ty else {
        return Err("only path types can appear in wire definitions".into());
    };
    let seg = path
        .path
        .segments
        .last()
        .ok_or_else(|| "empty type path".to_string())?;
    let name = seg.ident.to_string();
    let args: Vec<&syn::Type> = match &seg.arguments {
        syn::PathArguments::AngleBracketed(a) => a
            .args
            .iter()
            .filter_map(|a| match a {
                syn::GenericArgument::Type(t) => Some(t),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let arg = |i: usize| -> Result<&syn::Type, String> {
        args.get(i)
            .copied()
            .ok_or_else(|| format!("`{name}` needs a type argument at position {i}"))
    };
    match name.as_str() {
        "Option" if in_collection => {
            Ok(format!("({} | null)", rest_ts_type(arg(0)?, false, refs)?))
        }
        "Option" => Ok(format!("{} | null", rest_ts_type(arg(0)?, false, refs)?)),
        "Box" => rest_ts_type(arg(0)?, in_collection, refs),
        "Vec" => Ok(format!("{}[]", rest_ts_type(arg(0)?, true, refs)?)),
        "HashMap" | "BTreeMap" => Ok(format!(
            "Record<string, {}>",
            rest_ts_type(arg(1)?, true, refs)?
        )),
        "String" | "str" => Ok("string".into()),
        "bool" => Ok("boolean".into()),
        "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize" | "f32"
        | "f64" => Ok("number".into()),
        "Uuid" | "DateTime" => Ok("string".into()),
        "Value" | "JsonValue" => Ok("unknown".into()),
        other => {
            if !args.is_empty() {
                return Err(format!(
                    "`{other}` has generic arguments; wire types must be concrete"
                ));
            }
            refs.insert(other.to_string());
            Ok(other.to_string())
        }
    }
}

fn inline_object_type(fields: &[Field], flattened: &[String]) -> String {
    let mut parts = Vec::new();
    if !fields.is_empty() || flattened.is_empty() {
        let inner: Vec<String> = fields
            .iter()
            .map(|f| {
                let q = if f.optional { "?" } else { "" };
                format!("{}{q}: {}", f.name, f.ts_type)
            })
            .collect();
        parts.push(format!("{{ {} }}", inner.join("; ")));
    }
    parts.extend(flattened.iter().cloned());
    parts.join(" & ")
}

fn relative_ts_import(from_rel: &str, to_rel: &str) -> String {
    let from_dir = Path::new(from_rel).parent().unwrap_or(Path::new(""));
    let to_no_ext = to_rel.strip_suffix(".ts").unwrap_or(to_rel);
    let to_path = Path::new(to_no_ext);

    let from_comps: Vec<_> = from_dir.components().collect();
    let to_comps: Vec<_> = to_path.components().collect();
    let common = from_comps
        .iter()
        .zip(to_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut rel_parts: Vec<String> = Vec::new();
    for _ in common..from_comps.len() {
        rel_parts.push("..".to_string());
    }
    for comp in &to_comps[common..] {
        rel_parts.push(comp.as_os_str().to_string_lossy().to_string());
    }
    let joined = rel_parts.join("/");
    if joined.starts_with('.') {
        joined
    } else {
        format!("./{joined}")
    }
}

fn emit_rest_file(
    sources: &[&str],
    regenerate: &str,
    imports: &BTreeMap<String, BTreeSet<String>>,
    defs: &[(String, RestTypeDef)],
) -> String {
    let mut out = String::new();
    out.push_str("// AUTO-GENERATED by crates/lucidos-wire-codegen. Do not edit by hand.\n");
    out.push_str(&format!("// Source: {}\n", sources.join(", ")));
    out.push_str(&format!("// Regenerate: {regenerate}\n\n"));

    if !imports.is_empty() {
        for (module, names) in imports {
            let joined: Vec<&str> = names.iter().map(String::as_str).collect();
            out.push_str(&format!(
                "import type {{ {} }} from '{module}';\n",
                joined.join(", ")
            ));
        }
        out.push('\n');
    }

    for (name, def) in defs {
        emit_rest_def(&mut out, name, def);
    }

    out
}

fn emit_rest_def(out: &mut String, name: &str, def: &RestTypeDef) {
    match def {
        RestTypeDef::Interface {
            fields,
            flattened,
            doc,
        } => {
            emit_doc(out, doc, "");
            if flattened.is_empty() {
                out.push_str(&format!("export interface {name} {{\n"));
                for f in fields {
                    emit_field(out, f, "  ");
                }
                out.push_str("}\n\n");
            } else if fields.is_empty() {
                out.push_str(&format!(
                    "export type {name} = {};\n\n",
                    flattened.join(" & ")
                ));
            } else {
                out.push_str(&format!("export type {name} = {{\n"));
                for f in fields {
                    emit_field(out, f, "  ");
                }
                out.push_str(&format!("}} & {};\n\n", flattened.join(" & ")));
            }
        }
        RestTypeDef::Alias { ts_type, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} = {ts_type};\n\n"));
        }
        RestTypeDef::StringUnion { values, doc } => {
            emit_doc(out, doc, "");
            let body: Vec<String> = values.iter().map(|v| format!("'{v}'")).collect();
            out.push_str(&format!(
                "export type {name} =\n  | {};\n\n",
                body.join("\n  | ")
            ));
        }
        RestTypeDef::UntaggedUnion { members, doc } => {
            emit_doc(out, doc, "");
            if members.is_empty() {
                out.push_str(&format!("export type {name} = never;\n\n"));
            } else {
                out.push_str(&format!(
                    "export type {name} =\n  | {};\n\n",
                    members.join("\n  | ")
                ));
            }
        }
        RestTypeDef::TaggedUnion { tag, variants, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} =\n"));
            for v in variants {
                emit_doc(out, &v.doc, "  ");
                match &v.shape {
                    RestVariantShape::Unit => {
                        out.push_str(&format!("  | {{ {tag}: '{}' }}\n", v.name));
                    }
                    RestVariantShape::Newtype(inner) => {
                        out.push_str(&format!("  | ({{ {tag}: '{}' }} & {inner})\n", v.name));
                    }
                    RestVariantShape::Named(fields, flattened) => {
                        if fields.is_empty() && flattened.is_empty() {
                            out.push_str(&format!("  | {{ {tag}: '{}' }}\n", v.name));
                        } else if flattened.is_empty() {
                            out.push_str(&format!("  | {{\n      {tag}: '{}';\n", v.name));
                            for f in fields {
                                emit_field(out, f, "      ");
                            }
                            out.push_str("    }\n");
                        } else {
                            out.push_str(&format!("  | ({{\n      {tag}: '{}';\n", v.name));
                            for f in fields {
                                emit_field(out, f, "      ");
                            }
                            out.push_str(&format!("    }} & {})\n", flattened.join(" & ")));
                        }
                    }
                }
            }
            close_union(out);
        }
        RestTypeDef::AdjacentlyTaggedUnion {
            tag,
            content,
            variants,
            doc,
        } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} =\n"));
            for v in variants {
                emit_doc(out, &v.doc, "  ");
                match &v.shape {
                    RestVariantShape::Unit => {
                        out.push_str(&format!("  | {{ {tag}: '{}' }}\n", v.name));
                    }
                    RestVariantShape::Newtype(inner) => {
                        out.push_str(&format!(
                            "  | {{ {tag}: '{}'; {content}: {inner} }}\n",
                            v.name
                        ));
                    }
                    RestVariantShape::Named(fields, flattened) => {
                        out.push_str(&format!(
                            "  | {{ {tag}: '{}'; {content}: {} }}\n",
                            v.name,
                            inline_object_type(fields, flattened)
                        ));
                    }
                }
            }
            close_union(out);
        }
        RestTypeDef::ExternalUnion { variants, doc } => {
            emit_doc(out, doc, "");
            out.push_str(&format!("export type {name} =\n"));
            for v in variants {
                emit_doc(out, &v.doc, "  ");
                match &v.shape {
                    RestVariantShape::Unit => {
                        out.push_str(&format!("  | '{}'\n", v.name));
                    }
                    RestVariantShape::Newtype(inner) => {
                        out.push_str(&format!("  | {{ '{}': {inner} }}\n", v.name));
                    }
                    RestVariantShape::Named(fields, flattened) => {
                        if flattened.is_empty() {
                            out.push_str(&format!("  | {{\n      '{}': {{\n", v.name));
                            for f in fields {
                                emit_field(out, f, "        ");
                            }
                            out.push_str("      };\n    }\n");
                        } else {
                            out.push_str(&format!(
                                "  | {{ '{}': {} }}\n",
                                v.name,
                                inline_object_type(fields, flattened)
                            ));
                        }
                    }
                }
            }
            close_union(out);
        }
    }
}
