//! Stage immutable asset revisions and event definitions without holding the
//! control mutex. On conflict or validation failure nothing is published.
use super::*;

/// A control-side preflight finding. Clip indices are zero based. A warning
/// describes a valid replacement that may affect admission of future plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BankDiagnostic {
    pub warning: bool,
    pub event: Option<String>,
    pub clip: Option<usize>,
    pub asset: Option<String>,
    pub field: &'static str,
    pub reason: String,
    pub suggestion: &'static str,
}

impl BankDiagnostic {
    /// Stable code for preflight output. Keep the field and original clip
    /// alongside this code so an editor can locate the offending resource.
    pub fn diagnostic_code(&self) -> LogCode {
        if self.warning {
            LogCode::ConcurrencyTightened
        } else if self.field == "clips"
            || (self.asset.is_some() && self.event.is_none() && self.field == "path")
        {
            LogCode::AssetLoadFailed
        } else {
            LogCode::BankInvalid
        }
    }

    fn error(
        event: Option<&EventDefinition>,
        clip: Option<usize>,
        field: &'static str,
        error: EngineError,
        suggestion: &'static str,
    ) -> Self {
        let source = clip.and_then(|i| event.map(|e| &e.clips[i].asset));
        let mut reason = error.to_string();
        if let Some(asset) = source
            && field.starts_with("loop_")
        {
            reason.push_str(&format!(" (engine frames: {})", asset.frames()));
        }
        Self {
            warning: false,
            event: event.map(|e| e.name.clone()),
            clip,
            asset: source.map(|a| {
                a.name
                    .as_deref()
                    .map_or_else(|| format!("#{}", a.id.0), str::to_owned)
            }),
            field,
            reason,
            suggestion,
        }
    }

    /// Compare with a known previous cap, including unlimited (zero).
    pub fn concurrency_change(event: &EventDefinition, previous: u32) -> Option<Self> {
        let next = event.concurrency.max_instances;
        (next != 0 && (previous == 0 || next < previous)).then(|| Self {
            warning: true,
            event: Some(event.name.clone()),
            clip: None,
            asset: None,
            field: "max_instances",
            reason: format!(
                "concurrency tightened from {previous} to {next} (0 = unlimited); \
                existing voices above the cap block new admissions"
            ),
            suggestion: "Let old voices finish or stop excess loops before triggering again",
        })
    }
}

pub struct BankUpdate {
    owner: std::sync::Weak<ControlInner>,
    report_staging_errors: bool,
    base: AssetManager,
    staged: AssetManager,
    refreshed: HashMap<String, LoadMode>,
    definitions: Vec<EventDefinition>,
    original_events: HashMap<String, Arc<RegisteredEvent>>,
}

impl BankUpdate {
    /// Returns only versions already loaded in this transaction.
    pub fn refreshed_asset(&self, key: &str, mode: LoadMode) -> Option<Arc<AudioAsset>> {
        self.refreshed.get(key).filter(|&&m| m == mode)?;
        self.cached_asset(key, mode)
    }
    pub fn cached_asset(&self, key: &str, mode: LoadMode) -> Option<Arc<AudioAsset>> {
        self.try_cached_asset(key, mode).ok().flatten()
    }

    /// Ordinary registrations must not replace an asset loaded in another mode.
    pub fn try_cached_asset(
        &self,
        key: &str,
        mode: LoadMode,
    ) -> EngineResult<Option<Arc<AudioAsset>>> {
        Ok(self
            .staged
            .cached_bytes(key, mode)?
            .and_then(|id| self.staged.get(id)))
    }
    /// Disable automatic staging errors when an adapter collects them for a
    /// preflight report or supplies original file and clip locations itself.
    /// Validation and publication still report their own failures.
    pub fn set_staging_logging(&mut self, enabled: bool) {
        self.report_staging_errors = enabled;
    }

    fn staging_error(&self, code: LogCode, resource: &str, message: &str) {
        if self.report_staging_errors
            && let Some(owner) = self.owner.upgrade()
        {
            owner.logs.emit(code, resource, "", None, message);
        }
    }

    /// Repeated references within a bank share one decoded/probed version.
    pub fn load_bytes(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> EngineResult<Arc<AudioAsset>> {
        let id = if self.refreshed.contains_key(key) {
            self.staged
                .cached_bytes(key, mode)
                .inspect_err(|e| self.staging_error(LogCode::AssetLoadFailed, key, &e.to_string()))?
                .expect("staged key")
        } else {
            let id = self
                .staged
                .reload_bytes(key, bytes, extension, mode)
                .inspect_err(|e| {
                    self.staging_error(LogCode::AssetLoadFailed, key, &e.to_string())
                })?;
            self.refreshed.insert(key.to_owned(), mode);
            id
        };
        Ok(self.staged.get(id).expect("staged asset"))
    }

    pub fn add_event(&mut self, definition: EventDefinition) -> EngineResult<()> {
        if self.definitions.iter().any(|d| d.name == definition.name) {
            self.staging_error(LogCode::BankInvalid, &definition.name, "duplicate event");
            return Err(EngineError::DuplicateEvent(definition.name));
        }
        self.definitions.push(definition);
        Ok(())
    }
}

impl EngineControl {
    pub fn begin_bank_update(&self) -> BankUpdate {
        let state = self.lock_state();
        BankUpdate {
            owner: Arc::downgrade(&self.inner),
            report_staging_errors: true,
            base: state.assets.clone(),
            staged: state.assets.clone(),
            refreshed: HashMap::new(),
            definitions: Vec::new(),
            original_events: state
                .events
                .values()
                .map(|e| (e.name.clone(), e.clone()))
                .collect(),
        }
    }

    fn check_bank(
        &self,
        state: &ControlState,
        update: &BankUpdate,
        mut diagnostics: Option<&mut Vec<BankDiagnostic>>,
        code: LogCode,
    ) -> EngineResult<Vec<RealizePolicy>> {
        if !update.owner.ptr_eq(&Arc::downgrade(&self.inner))
            || !state.assets.same_registry(&update.base)
        {
            if diagnostics.is_none() {
                self.report_diagnostic(
                    code,
                    "",
                    "assets",
                    None,
                    "asset registry changed during bank build",
                );
            }
            return Err(EngineError::InvalidValue(
                "asset registry changed during bank build",
            ));
        }
        let mut policies = Vec::with_capacity(update.definitions.len());
        for event in &update.definitions {
            let old = update.original_events.get(&event.name);
            let current = state
                .event_names
                .get(&event.name)
                .and_then(|id| state.events.get(id));
            if let (Some(rows), Some(old)) = (diagnostics.as_deref_mut(), old) {
                rows.extend(BankDiagnostic::concurrency_change(
                    event,
                    old.concurrency.max_instances,
                ));
            }
            let mut report = |clip, field, error: EngineError, suggestion| {
                let Some(rows) = diagnostics.as_deref_mut() else {
                    self.report_diagnostic(code, &event.name, field, clip, &error.to_string());
                    return Err(error);
                };
                rows.push(BankDiagnostic::error(
                    Some(event),
                    clip,
                    field,
                    error,
                    suggestion,
                ));
                Ok(())
            };
            if old.map(Arc::as_ptr) != current.map(Arc::as_ptr) {
                report(
                    None,
                    "name",
                    EngineError::InvalidValue("event changed during bank build"),
                    "Rebuild against the current event registry",
                )?;
            }
            policies.push(self.validate_definition(state, &update.staged, event, true, report)?);
        }
        self.check_event_capacity(state, &update.definitions)
            .inspect_err(|e| {
                if diagnostics.is_none() {
                    self.report_diagnostic(code, "", "max_event_states", None, &e.to_string());
                }
            })?;
        Ok(policies)
    }

    fn check_payload(current: &AssetManager, staged: &AssetManager) -> Result<(), AssetError> {
        let used = staged.memory_usage_bytes();
        if let Some(limit) = current.memory_budget()
            && used > limit
        {
            return Err(AssetError::MemoryBudgetExceeded {
                used_bytes: 0,
                requested_bytes: used,
                budget_bytes: limit,
            });
        }
        Ok(())
    }

    /// Run the same checks as publication without changing content, advancing
    /// selection or consuming IDs. A subsequent commit always rechecks its inputs.
    pub fn validate_bank_update(&self, update: &BankUpdate) -> EngineResult<()> {
        let mut state = self.lock_state();
        self.check_bank(&state, update, None, LogCode::BankInvalid)?;
        state
            .with_assets(|assets| Self::check_payload(assets, &update.staged))
            .inspect_err(|e| {
                self.report_diagnostic(
                    LogCode::BankInvalid,
                    "",
                    "memory_bytes",
                    None,
                    &e.to_string(),
                )
            })?;
        Ok(())
    }

    /// Collect field-level errors and concurrency warnings without publishing.
    /// A stale asset registry invalidates the entire snapshot; rebuild it first.
    pub fn diagnose_bank_update(&self, update: &BankUpdate) -> Vec<BankDiagnostic> {
        let mut state = self.lock_state();
        let mut rows = Vec::new();
        if let Err(error) = self.check_bank(&state, update, Some(&mut rows), LogCode::BankInvalid) {
            let (field, fix) = match error {
                EngineError::CapacityExceeded(_) => (
                    "max_event_states",
                    "Reduce stateful events or raise max_event_states",
                ),
                _ => (
                    "assets",
                    "Rebuild the bank against this engine's current registry",
                ),
            };
            rows.push(BankDiagnostic::error(None, None, field, error, fix));
        }
        if let Err(error) = state.with_assets(|assets| Self::check_payload(assets, &update.staged))
        {
            rows.push(BankDiagnostic::error(
                None,
                None,
                "memory_bytes",
                error.into(),
                "Allow space for both old and new payloads or reduce asset size",
            ));
        }
        rows
    }

    pub fn commit_bank_update(&self, update: BankUpdate) -> EngineResult<Vec<EventId>> {
        let mut state = self.lock_state();
        let policies = self.check_bank(&state, &update, None, LogCode::BankCommitFailed)?;
        // Finish all fallible checks (including pending loader reservations)
        // before touching either registry. The same lock protects both updates.
        state
            .with_assets(|assets| {
                Self::check_payload(assets, &update.staged)?;
                *assets = update.staged;
                Ok(())
            })
            .inspect_err(|e| {
                self.report_diagnostic(
                    LogCode::BankCommitFailed,
                    "",
                    "memory_bytes",
                    None,
                    &e.to_string(),
                )
            })?;
        let ids: Vec<_> = update
            .definitions
            .into_iter()
            .zip(policies)
            .map(|(mut event, policy)| {
                event.on_realize = policy;
                Self::publish_definition(&mut state, event)
            })
            .collect();
        drop(state);
        self.report_diagnostic(
            LogCode::BankPublished,
            "",
            "events",
            None,
            &format!("published {} events", ids.len()),
        );
        Ok(ids)
    }

    /// Explicit content reload; ordinary loads remain cache lookups.
    pub fn reload_asset_bytes(
        &self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> EngineResult<AssetId> {
        let mut update = self.begin_bank_update();
        let id = update.load_bytes(key, bytes, extension, mode)?.id;
        self.commit_bank_update(update)?;
        Ok(id)
    }
}
