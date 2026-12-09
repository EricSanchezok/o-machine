// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarative extension configuration console (`om ext config <id> [show | set | unset | test]`)
//! and interactive `cliclack` configuration wizard used both standalone and on `om ext install`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read as _};

use clap::{Args, Subcommand};
use host::theme::{is_interactive_tty, muted, render_header, success_badge, warning_badge};
use proto::{
    ConfigApplyAction, ConfigFieldSpec, ConfigFieldType, ExtensionConfigPatchRequest,
    ExtensionConfigPatchResult, ExtensionConfigView, ExtensionId, ExtensionRuntimeState, Value,
};
use sdk::OMachineClient;
use zeroize::Zeroize as _;

use crate::cli::ui::{print_extension_config_test_result, print_extension_config_view, print_json};
use crate::env::detect_color_mode;
use crate::error::{CliError, Result};
use crate::target::{ConnectionTarget, TargetOptions};

const CUSTOM_SUGGESTION_SENTINEL: &str = "\x00__custom__";
const UNSET_SUGGESTION_SENTINEL: &str = "\x00__unset__";
const WIZARD_SELECT_MAX_ROWS: usize = 12;

/// Arguments for `om ext config <id> [show | set | unset | test]`.
#[derive(Debug, Args)]
pub struct ExtConfigArgs {
    /// Installed extension identifier.
    pub id: String,
    /// Config operation (`show`, `set`, `unset`, `test`; defaults to interactive wizard on TTY or `show`).
    #[command(subcommand)]
    pub action: Option<ExtConfigCommand>,
}

/// Subcommands under `om ext config <id>`.
#[derive(Debug, Subcommand)]
pub enum ExtConfigCommand {
    /// Show declared config fields, redacted secret presence, effective values, and missing items.
    Show,
    /// Atomically update one or more config fields (`KEY=VALUE`, `--secret-stdin`, `--secret-file`).
    Set(ExtConfigSetArgs),
    /// Clear one or more stored config fields or legacy unknown keys.
    Unset {
        /// Config field keys to clear.
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Invoke the extension's declared `config.test_action` connectivity probe.
    Test,
}

/// Arguments for `om ext config <id> set`.
///
/// Implements redacted [`fmt::Debug`] and [`Drop`] zeroization so inline secrets are never logged.
#[derive(Args)]
pub struct ExtConfigSetArgs {
    /// Key-value assignments (`KEY=VALUE`; for secrets prefer `--secret-stdin` or `--secret-file`).
    pub assignments: Vec<String>,
    /// Read a `secret = true` field's value from `stdin` (pass the field key, e.g. `--secret-stdin api_key`).
    #[arg(long = "secret-stdin", value_name = "KEY")]
    pub secret_stdin: Option<String>,
    /// Read a `secret = true` field's value from a UTF-8 file (`KEY=PATH`, repeatable).
    #[arg(long = "secret-file", value_name = "KEY=PATH")]
    pub secret_files: Vec<String>,
}

impl fmt::Debug for ExtConfigSetArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtConfigSetArgs")
            .field("assignments_count", &self.assignments.len())
            .field("secret_stdin", &self.secret_stdin)
            .field("secret_files_count", &self.secret_files.len())
            .finish()
    }
}

impl Drop for ExtConfigSetArgs {
    fn drop(&mut self) {
        for raw in &mut self.assignments {
            raw.zeroize();
        }
    }
}

/// Executes `om ext config <id> [show | set | unset | test]`.
pub async fn run_ext_config(
    target_opts: &TargetOptions,
    args: ExtConfigArgs,
    json_out: bool,
) -> Result<()> {
    let ext_id = ExtensionId::new(args.id.trim())?;
    let target = ConnectionTarget::resolve(target_opts)?;

    match args.action {
        None => {
            if !json_out && is_interactive_tty() {
                let _ = run_config_wizard(&target.client, ext_id.as_str()).await?;
                Ok(())
            } else {
                run_show(&target.client, ext_id.as_str(), json_out).await
            }
        }
        Some(ExtConfigCommand::Show) => run_show(&target.client, ext_id.as_str(), json_out).await,
        Some(ExtConfigCommand::Set(set_args)) => {
            run_set(&target.client, ext_id, set_args, json_out).await
        }
        Some(ExtConfigCommand::Unset { keys }) => {
            run_unset(&target.client, ext_id, keys, json_out).await
        }
        Some(ExtConfigCommand::Test) => run_test(&target.client, ext_id.as_str(), json_out).await,
    }
}

async fn run_show(client: &OMachineClient, id: &str, json_out: bool) -> Result<()> {
    let view = client.extensions().config_get(id).await?;
    if json_out {
        print_json(&view)
    } else {
        print_extension_config_view(&view);
        Ok(())
    }
}

async fn run_set(
    client: &OMachineClient,
    ext_id: ExtensionId,
    args: ExtConfigSetArgs,
    json_out: bool,
) -> Result<()> {
    if args.assignments.is_empty() && args.secret_stdin.is_none() && args.secret_files.is_empty() {
        return Err(CliError::InvalidArgument(
            "provide at least one KEY=VALUE, --secret-stdin KEY, or --secret-file KEY=PATH"
                .to_owned(),
        ));
    }

    let view = client.extensions().config_get(ext_id.as_str()).await?;
    if view.schema.fields.is_empty() {
        return Err(CliError::InvalidArgument(format!(
            "extension '{}' does not declare any [config] fields",
            ext_id.as_str()
        )));
    }

    let mut set_map: BTreeMap<String, Value> = BTreeMap::new();
    let mode = detect_color_mode();

    for raw in &args.assignments {
        let Some((raw_key, raw_val)) = raw.split_once('=') else {
            return Err(CliError::InvalidArgument(format!(
                "invalid assignment '{raw}' (expected KEY=VALUE)"
            )));
        };
        let key = raw_key.trim();
        let field = lookup_field(&view, key)?;
        ensure_unique_key(&set_map, key)?;
        if field.secret && !json_out {
            eprintln!(
                "{}",
                warning_badge(
                    &format!(
                        "Passing secret field '{}' via CLI argument may be recorded in shell history; prefer `--secret-stdin {}` or `--secret-file {}=PATH`.",
                        field.key, field.key, field.key
                    ),
                    mode
                )
            );
        }
        let parsed = field
            .parse_cli_value(raw_val)
            .map_err(CliError::InvalidArgument)?;
        set_map.insert(field.key.clone(), parsed);
    }

    if let Some(raw_key) = args.secret_stdin.as_deref() {
        let key = raw_key.trim();
        let field = lookup_secret_field(&view, key, "--secret-stdin")?;
        ensure_unique_key(&set_map, key)?;
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        let secret = strip_trailing_newline(&buf);
        buf.zeroize();
        let val = Value::String(secret);
        field
            .validate_value(&val)
            .map_err(CliError::InvalidArgument)?;
        set_map.insert(field.key.clone(), val);
    }

    for spec in &args.secret_files {
        let Some((raw_key, raw_path)) = spec.split_once('=') else {
            return Err(CliError::InvalidArgument(format!(
                "invalid --secret-file '{spec}' (expected KEY=PATH)"
            )));
        };
        let key = raw_key.trim();
        let path = raw_path.trim();
        if path.is_empty() {
            return Err(CliError::InvalidArgument(format!(
                "--secret-file for '{key}' requires a non-empty file path"
            )));
        }
        let field = lookup_secret_field(&view, key, "--secret-file")?;
        ensure_unique_key(&set_map, key)?;
        let mut buf = tokio::fs::read_to_string(path).await.map_err(|err| {
            CliError::InvalidArgument(format!("failed to read --secret-file '{path}': {err}"))
        })?;
        let secret = strip_trailing_newline(&buf);
        buf.zeroize();
        let val = Value::String(secret);
        field
            .validate_value(&val)
            .map_err(CliError::InvalidArgument)?;
        set_map.insert(field.key.clone(), val);
    }

    let mut req = ExtensionConfigPatchRequest {
        id: ext_id,
        set: set_map,
        unset: BTreeSet::new(),
    };
    let result = client.extensions().config_patch(&req).await;
    zeroize_patch_values(&mut req.set);
    let result = result?;

    render_patch_result(&result, json_out)
}

async fn run_unset(
    client: &OMachineClient,
    ext_id: ExtensionId,
    keys: Vec<String>,
    json_out: bool,
) -> Result<()> {
    let mut unset = BTreeSet::new();
    for raw in keys {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CliError::InvalidArgument(
                "config key to unset must not be empty".to_owned(),
            ));
        }
        unset.insert(trimmed.to_owned());
    }
    let req = ExtensionConfigPatchRequest {
        id: ext_id,
        set: BTreeMap::new(),
        unset,
    };
    let result = client.extensions().config_patch(&req).await?;
    render_patch_result(&result, json_out)
}

async fn run_test(client: &OMachineClient, id: &str, json_out: bool) -> Result<()> {
    let report = client.extensions().config_test(id).await?;
    if json_out {
        print_json(&report)
    } else {
        print_extension_config_test_result(id, &report);
        Ok(())
    }
}

/// Runs the interactive `cliclack` configuration wizard for extension `id`.
///
/// Returns `Ok(Some(patch_result))` when changes were saved, or `Ok(None)` when the extension
/// declares no fields, no changes were made, or the user cancelled with Ctrl-C / Esc.
pub async fn run_config_wizard(
    client: &OMachineClient,
    id: &str,
) -> Result<Option<ExtensionConfigPatchResult>> {
    let ext_id = ExtensionId::new(id.trim())?;
    let view = client.extensions().config_get(ext_id.as_str()).await?;
    let mode = detect_color_mode();

    if view.schema.fields.is_empty() {
        println!(
            "{}",
            muted(
                &format!("Extension '{ext_id}' declares no configuration fields."),
                mode
            )
        );
        return Ok(None);
    }

    println!();
    if handle_wizard_io(cliclack::intro(render_header(
        &format!("Configure Extension · {}", view.extension_id),
        mode,
    )))?
    .is_none()
    {
        return Ok(None);
    }

    let mut state = WizardState::from_view(&view);
    for field in &view.schema.fields {
        if !state.is_visible(&view, field) {
            continue;
        }
        let Some(()) = prompt_field(&view, field, &mut state)? else {
            let _ = cliclack::outro_cancel("Configuration cancelled. No changes were saved.");
            zeroize_patch_values(&mut state.set_patch);
            return Ok(None);
        };
    }

    if state.set_patch.is_empty() && state.unset_patch.is_empty() {
        let _ = cliclack::outro("No configuration changes made.");
        return Ok(None);
    }

    let mut req = ExtensionConfigPatchRequest {
        id: ext_id.clone(),
        set: state.set_patch,
        unset: state.unset_patch,
    };
    let result = client.extensions().config_patch(&req).await;
    zeroize_patch_values(&mut req.set);
    let result = result?;

    let summary_msg = format_apply_summary(&result);
    let _ = cliclack::outro(summary_msg);

    if !result.config.missing_required.is_empty() {
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Still missing required field(s): {} — run `om ext config {}` to complete setup.",
                    result.config.missing_required.join(", "),
                    result.extension.id
                ),
                mode
            )
        );
    }

    if result.config.schema.test_action.is_some()
        && matches!(
            result.extension.management,
            proto::ExtensionManagement::Supervised {
                state: ExtensionRuntimeState::Running,
                ..
            }
        )
        && let Some(true) = handle_wizard_io(
            cliclack::confirm("Run extension configuration test now?")
                .initial_value(true)
                .interact(),
        )?
    {
        match client.extensions().config_test(ext_id.as_str()).await {
            Ok(report) => print_extension_config_test_result(ext_id.as_str(), &report),
            Err(err) => println!(
                "{}",
                warning_badge(&format!("Configuration test failed: {err}"), mode)
            ),
        }
    }

    Ok(Some(result))
}

struct WizardState {
    working_values: BTreeMap<String, Value>,
    set_secrets: BTreeSet<String>,
    set_patch: BTreeMap<String, Value>,
    unset_patch: BTreeSet<String>,
}

impl WizardState {
    fn from_view(view: &ExtensionConfigView) -> Self {
        let set_secrets = view
            .secrets
            .iter()
            .filter(|(_, st)| st.is_set)
            .map(|(k, _)| k.clone())
            .collect();
        Self {
            working_values: view.values.clone(),
            set_secrets,
            set_patch: BTreeMap::new(),
            unset_patch: BTreeSet::new(),
        }
    }

    fn effective_value<'a>(
        &'a self,
        view: &'a ExtensionConfigView,
        key: &str,
    ) -> Option<&'a Value> {
        self.working_values
            .get(key)
            .or_else(|| view.schema.field(key).and_then(|f| f.default.as_ref()))
    }

    fn is_visible(&self, view: &ExtensionConfigView, field: &ConfigFieldSpec) -> bool {
        match &field.visible_when {
            None => true,
            Some(cond) => cond.matches(self.effective_value(view, &cond.field)),
        }
    }

    fn record_non_secret(
        &mut self,
        view: &ExtensionConfigView,
        field: &ConfigFieldSpec,
        new_val: Value,
    ) {
        let baseline = view.values.get(&field.key).or(field.default.as_ref());
        self.working_values
            .insert(field.key.clone(), new_val.clone());
        if baseline != Some(&new_val) {
            self.set_patch.insert(field.key.clone(), new_val);
            self.unset_patch.remove(&field.key);
        }
    }

    fn record_clear_non_secret(&mut self, view: &ExtensionConfigView, field: &ConfigFieldSpec) {
        self.working_values.remove(&field.key);
        self.set_patch.remove(&field.key);
        if view.values.contains_key(&field.key) {
            self.unset_patch.insert(field.key.clone());
        }
    }
}

fn prompt_field(
    view: &ExtensionConfigView,
    field: &ConfigFieldSpec,
    state: &mut WizardState,
) -> Result<Option<()>> {
    if field.secret {
        return prompt_secret_field(field, state);
    }
    match field.field_type {
        ConfigFieldType::Enum => prompt_enum_field(view, field, state),
        ConfigFieldType::Boolean => prompt_bool_field(view, field, state),
        ConfigFieldType::String => prompt_string_field(view, field, state),
        ConfigFieldType::Integer | ConfigFieldType::Number | ConfigFieldType::StringList => {
            prompt_typed_input_field(view, field, state)
        }
    }
}

fn build_field_prompt_label(field: &ConfigFieldSpec) -> String {
    let mut label = if field.display_title() == field.key {
        field.key.clone()
    } else {
        format!("{} [{}]", field.display_title(), field.key)
    };
    if field.deprecated {
        label.push_str(" (deprecated)");
    }
    if let Some(desc) = &field.description {
        label.push_str(" — ");
        label.push_str(desc);
    }
    label
}

fn prompt_secret_field(field: &ConfigFieldSpec, state: &mut WizardState) -> Result<Option<()>> {
    let already_set = state.set_secrets.contains(&field.key);
    let hint = if already_set {
        "currently set; press Enter to keep existing"
    } else if field.required {
        "required"
    } else {
        "optional; press Enter to skip"
    };
    let prompt = format!("{} ({hint})", build_field_prompt_label(field));
    let field_clone = field.clone();
    let Some(raw) = handle_wizard_io(
        cliclack::password(prompt)
            .mask('•')
            .allow_empty()
            .validate(move |input: &String| {
                if input.is_empty() {
                    if field_clone.required && !already_set {
                        return Err("This secret field is required.".to_owned());
                    }
                    return Ok(());
                }
                field_clone.validate_value(&Value::String(input.clone()))
            })
            .interact(),
    )?
    else {
        return Ok(None);
    };

    if !raw.is_empty() {
        state.set_secrets.insert(field.key.clone());
        state
            .set_patch
            .insert(field.key.clone(), Value::String(raw));
        state.unset_patch.remove(&field.key);
    }
    Ok(Some(()))
}

fn prompt_enum_field(
    view: &ExtensionConfigView,
    field: &ConfigFieldSpec,
    state: &mut WizardState,
) -> Result<Option<()>> {
    let current = state
        .effective_value(view, &field.key)
        .and_then(Value::as_str)
        .map(str::to_owned);
    let default_str = field.default.as_ref().and_then(Value::as_str);

    let mut select =
        cliclack::select(build_field_prompt_label(field)).max_rows(WIZARD_SELECT_MAX_ROWS);
    for opt in &field.options {
        let hint = if default_str == Some(opt.as_str()) {
            "default"
        } else {
            ""
        };
        select = select.item(opt.clone(), opt, hint);
    }
    if let Some(init) = current
        .filter(|cur| field.options.iter().any(|o| o == cur))
        .or_else(|| field.options.first().cloned())
    {
        select = select.initial_value(init);
    }

    let Some(chosen) = handle_wizard_io(select.interact())? else {
        return Ok(None);
    };
    state.record_non_secret(view, field, Value::String(chosen));
    Ok(Some(()))
}

fn prompt_bool_field(
    view: &ExtensionConfigView,
    field: &ConfigFieldSpec,
    state: &mut WizardState,
) -> Result<Option<()>> {
    let current = state
        .effective_value(view, &field.key)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(chosen) = handle_wizard_io(
        cliclack::confirm(build_field_prompt_label(field))
            .initial_value(current)
            .interact(),
    )?
    else {
        return Ok(None);
    };
    state.record_non_secret(view, field, Value::Bool(chosen));
    Ok(Some(()))
}

fn prompt_string_field(
    view: &ExtensionConfigView,
    field: &ConfigFieldSpec,
    state: &mut WizardState,
) -> Result<Option<()>> {
    let suggestions = collect_merged_suggestions(view, field);
    let current = state
        .effective_value(view, &field.key)
        .and_then(Value::as_str)
        .map(str::to_owned);

    if !suggestions.is_empty() {
        let mut select = cliclack::select(build_field_prompt_label(field))
            .filter_mode()
            .max_rows(WIZARD_SELECT_MAX_ROWS);
        let default_str = field.default.as_ref().and_then(Value::as_str);

        for item in &suggestions {
            let hint = if default_str == Some(item.as_str()) {
                "default"
            } else {
                ""
            };
            select = select.item(item.clone(), item, hint);
        }
        select = select.item(
            CUSTOM_SUGGESTION_SENTINEL.to_owned(),
            "Enter custom value...",
            "Type any custom string",
        );
        if !field.required && field.default.is_none() {
            select = select.item(
                UNSET_SUGGESTION_SENTINEL.to_owned(),
                "(Leave unset)",
                "Optional",
            );
        }
        if let Some(cur) = &current {
            if suggestions.iter().any(|s| s == cur) {
                select = select.initial_value(cur.clone());
            } else {
                select = select.initial_value(CUSTOM_SUGGESTION_SENTINEL.to_owned());
            }
        }

        let Some(chosen) = handle_wizard_io(select.interact())? else {
            return Ok(None);
        };
        if chosen == UNSET_SUGGESTION_SENTINEL {
            state.record_clear_non_secret(view, field);
            return Ok(Some(()));
        }
        if chosen != CUSTOM_SUGGESTION_SENTINEL {
            state.record_non_secret(view, field, Value::String(chosen));
            return Ok(Some(()));
        }
    }

    prompt_typed_input_field(view, field, state)
}

fn prompt_typed_input_field(
    view: &ExtensionConfigView,
    field: &ConfigFieldSpec,
    state: &mut WizardState,
) -> Result<Option<()>> {
    let current = state
        .effective_value(view, &field.key)
        .map(format_input_initial);
    let prompt = if field.field_type == ConfigFieldType::StringList {
        format!("{} (comma-separated)", build_field_prompt_label(field))
    } else {
        build_field_prompt_label(field)
    };

    let field_clone = field.clone();
    let mut input =
        cliclack::input(prompt)
            .required(field.required)
            .validate(move |raw: &String| {
                if raw.is_empty() && !field_clone.required {
                    return Ok(());
                }
                field_clone.parse_cli_value(raw).map(|_| ())
            });
    if let Some(init) = current {
        input = input.default_input(&init);
    }

    let Some(raw): Option<String> = handle_wizard_io(input.interact())? else {
        return Ok(None);
    };
    if raw.is_empty() && !field.required {
        state.record_clear_non_secret(view, field);
        return Ok(Some(()));
    }
    let parsed = field
        .parse_cli_value(&raw)
        .map_err(CliError::InvalidArgument)?;
    state.record_non_secret(view, field, parsed);
    Ok(Some(()))
}

fn collect_merged_suggestions(view: &ExtensionConfigView, field: &ConfigFieldSpec) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in &field.suggestions {
        if seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    if let Some(source) = field.suggestion_source
        && let Some(dynamic) = view.resolved_sources.get(&source)
    {
        for item in dynamic {
            if seen.insert(item.clone()) {
                out.push(item.clone());
            }
        }
    }
    out
}

fn format_input_initial(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn render_patch_result(result: &ExtensionConfigPatchResult, json_out: bool) -> Result<()> {
    if json_out {
        return print_json(result);
    }
    let mode = detect_color_mode();
    let msg = format_apply_summary(result);
    match result.applied {
        ConfigApplyAction::StoppedForConfig => println!("{}", warning_badge(&msg, mode)),
        _ => println!("{}", success_badge(&msg, mode)),
    }
    if !result.config.missing_required.is_empty() {
        println!(
            "{}",
            warning_badge(
                &format!(
                    "Missing required field(s): {} — run `om ext config {}` to finish setup.",
                    result.config.missing_required.join(", "),
                    result.extension.id
                ),
                mode
            )
        );
    }
    Ok(())
}

fn format_apply_summary(result: &ExtensionConfigPatchResult) -> String {
    let ext = &result.extension;
    let rev = result.config.revision;
    let state_str = match &ext.management {
        proto::ExtensionManagement::Supervised { state, .. } => state.as_str(),
        proto::ExtensionManagement::External { .. } => "external",
    };
    match result.applied {
        ConfigApplyAction::HotNotified => format!(
            "Updated config for '{}' (rev {rev}) and pushed live reload (state: {state_str}).",
            ext.id
        ),
        ConfigApplyAction::Restarted => format!(
            "Updated config for '{}' (rev {rev}) and restarted extension (state: {state_str}, connected: {}).",
            ext.id, ext.connected
        ),
        ConfigApplyAction::Started => format!(
            "Saved config for '{}' (rev {rev}) and started extension (state: {state_str}, connected: {}).",
            ext.id, ext.connected
        ),
        ConfigApplyAction::StoppedForConfig => format!(
            "Updated config for '{}' (rev {rev}); stopped extension until required fields are provided (state: {state_str}).",
            ext.id
        ),
        ConfigApplyAction::SavedInactive => format!(
            "Saved config for '{}' (rev {rev}, state: {state_str}).",
            ext.id
        ),
        ConfigApplyAction::NoOp => format!(
            "Configuration for '{}' unchanged (rev {rev}, state: {state_str}).",
            ext.id
        ),
    }
}

fn lookup_field<'a>(view: &'a ExtensionConfigView, key: &str) -> Result<&'a ConfigFieldSpec> {
    view.schema.field(key).ok_or_else(|| {
        CliError::InvalidArgument(format!(
            "unknown config field '{key}' for extension '{}'",
            view.extension_id
        ))
    })
}

fn lookup_secret_field<'a>(
    view: &'a ExtensionConfigView,
    key: &str,
    flag: &str,
) -> Result<&'a ConfigFieldSpec> {
    let field = lookup_field(view, key)?;
    if !field.secret {
        return Err(CliError::InvalidArgument(format!(
            "field '{key}' is not declared secret = true; pass '{key}=<value>' instead of {flag}"
        )));
    }
    Ok(field)
}

fn ensure_unique_key(map: &BTreeMap<String, Value>, key: &str) -> Result<()> {
    if map.contains_key(key) {
        return Err(CliError::InvalidArgument(format!(
            "config field '{key}' specified more than once in the same command"
        )));
    }
    Ok(())
}

fn strip_trailing_newline(raw: &str) -> String {
    raw.trim_end_matches(['\r', '\n']).to_owned()
}

fn zeroize_patch_values(map: &mut BTreeMap<String, Value>) {
    for val in map.values_mut() {
        if let Value::String(s) = val {
            s.zeroize();
        }
    }
}

fn handle_wizard_io<T>(res: io::Result<T>) -> Result<Option<T>> {
    match res {
        Ok(val) => Ok(Some(val)),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Ok(None),
        Err(err) => Err(CliError::Io(err)),
    }
}
