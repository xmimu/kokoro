//! Stage immutable asset revisions and event definitions without holding the
//! control mutex. On conflict or validation failure nothing is published.
use super::*;

pub struct BankUpdate {
    owner: std::sync::Weak<ControlInner>,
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
    /// Repeated references within a bank share one decoded/probed version.
    pub fn load_bytes(
        &mut self,
        key: &str,
        bytes: &[u8],
        extension: Option<&str>,
        mode: LoadMode,
    ) -> EngineResult<Arc<AudioAsset>> {
        let id = if let Some(old) = self.refreshed.get(key) {
            if *old != mode {
                return Err(AssetError::LoadModeMismatch(key.into()).into());
            }
            self.staged.get_by_name(key).expect("staged key")
        } else {
            let id = self.staged.reload_bytes(key, bytes, extension, mode)?;
            self.refreshed.insert(key.to_owned(), mode);
            id
        };
        Ok(self.staged.get(id).expect("staged asset"))
    }

    pub fn add_event(&mut self, definition: EventDefinition) -> EngineResult<()> {
        if self.definitions.iter().any(|d| d.name == definition.name) {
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
    ) -> EngineResult<Vec<RealizePolicy>> {
        if !update.owner.ptr_eq(&Arc::downgrade(&self.inner))
            || !state.assets.same_registry(&update.base)
        {
            return Err(EngineError::InvalidValue(
                "asset registry changed during bank build",
            ));
        }
        for event in &update.definitions {
            let old = update.original_events.get(&event.name);
            let current = state
                .event_names
                .get(&event.name)
                .and_then(|id| state.events.get(id));
            if old.map(Arc::as_ptr) != current.map(Arc::as_ptr) {
                return Err(EngineError::InvalidValue("event changed during bank build"));
            }
            if event.clips.iter().any(|clip| {
                !update
                    .staged
                    .get(clip.asset.id)
                    .is_some_and(|a| Arc::ptr_eq(&a, &clip.asset))
            }) {
                return Err(EngineError::InvalidValue(
                    "event references stale or foreign asset",
                ));
            }
        }
        self.check_event_capacity(state, &update.definitions)?;
        update
            .definitions
            .iter()
            .map(|e| self.validate_definition(state, e, true))
            .collect()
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
        self.check_bank(&state, update)?;
        state.with_assets(|assets| Self::check_payload(assets, &update.staged))?;
        Ok(())
    }

    pub fn commit_bank_update(&self, update: BankUpdate) -> EngineResult<Vec<EventId>> {
        let mut state = self.lock_state();
        let policies = self.check_bank(&state, &update)?;
        // Finish all fallible checks (including pending loader reservations)
        // before touching either registry. The same lock protects both updates.
        state.with_assets(|assets| {
            Self::check_payload(assets, &update.staged)?;
            *assets = update.staged;
            Ok(())
        })?;
        Ok(update
            .definitions
            .into_iter()
            .zip(policies)
            .map(|(mut event, policy)| {
                event.on_realize = policy;
                Self::publish_definition(&mut state, event)
            })
            .collect())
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
