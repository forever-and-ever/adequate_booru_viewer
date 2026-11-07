use super::*;
use crate::configuration::MirrorPolicy;

impl Bayonet {
    fn autocomplete(&mut self, ui: &mut egui::Ui, cycle: Option<GroupCycle>, accept: bool) -> bool {
        if active_pattern(&self.tag_entry).is_some() {
            self.query_completion.clear();
            return false;
        }
        let Some(prefix) = active_prefix(&self.tag_entry) else {
            self.query_completion.clear();
            return false;
        };
        // Suggestion lookups walk chunked bitmap ranges — far too expensive
        // for the UI thread. A keystroke requests them from the refresh
        // worker; results land via `Event::Suggested` and render from here.
        if let Err(err) =
            self.query_completion
                .demand(&prefix.body, &mut self.suggest_serial, &self.worker)
        {
            self.status = format!("{err:#}");
        }
        if let Some(suggestion) =
            self.query_completion
                .choose(ui, cycle, accept, abv_contract::Completion::Query, |_| true)
        {
            self.complete_active(&suggestion, prefix.negative);
            return true;
        }
        false
    }

    fn complete_active(&mut self, suggestion: &TagSuggestion, negative: bool) {
        let polarity = if negative {
            TagPolarity::Negative
        } else {
            TagPolarity::Positive
        };
        if let Some(tag) = Tag::forge(&suggestion.tag) {
            self.add_atom(QueryAtom::Tag(tag), polarity);
        }
        self.tag_entry.clear();
    }

    pub(super) fn left_panel(&mut self, ui: &mut egui::Ui, navigator: &mut PanelNavigator) {
        ui.set_width(ui.available_width());
        let _header = ApplicationHeader::new("ADEQUATE BOORU VIEWER").show(
            ui,
            &mut self.guide,
            &mut self.settings,
            &mut self.water,
        );
        ui.add_space(5.0);
        let mut panels = navigator.frame(ui.ctx());
        if self.focus_tag_entry {
            let id = ui.make_persistent_id("reference-query");
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                true,
            );
            state.set_open(true);
            state.store(ui.ctx());
            panels.activate(ui, "reference-query");
        }
        self.panel(
            &mut panels,
            ui,
            "filter-library",
            "filter library",
            true,
            |this, ui| this.filter_library_panel(ui),
        );
        self.panel(
            &mut panels,
            ui,
            "active-filter",
            "active filter",
            true,
            |this, ui| this.active_filter_panel(ui),
        );
        self.panel(
            &mut panels,
            ui,
            "reference-query",
            "reference query",
            true,
            |this, ui| {
                this.query_panel(ui);
            },
        );
        self.panel(
            &mut panels,
            ui,
            "gallery-controls",
            "gallery",
            false,
            |this, ui| this.gallery_panel(ui),
        );
        self.panel(&mut panels, ui, "ui-controls", "ui", false, |this, ui| {
            this.ui_panel(ui);
        });
        self.panel(
            &mut panels,
            ui,
            "index-status",
            "index status",
            false,
            |this, ui| this.index_status_panel(ui),
        );
    }

    fn panel(
        &mut self,
        panels: &mut eternalist_apps::panel_navigation::PanelFrame<'_>,
        ui: &mut egui::Ui,
        id: &'static str,
        title: &'static str,
        default_open: bool,
        add: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        let open = self.panel_folds.get(id).copied().unwrap_or(default_open);
        let section = panels.panel(ui, id, title, open, |ui| add(self, ui));
        crate::witness::response(ui, abv_contract::Target::Panel(id), &section.header);
        if let Some(wake) = section.wake.as_ref() {
            let _prior = self
                .panel_folds
                .insert(id.to_owned(), matches!(wake.flux, chrome::FoldFlux::Open));
            self.inscribe_durable_state();
        }
        self.water.fold(section.wake);
    }

    fn active_filter_panel(&mut self, ui: &mut egui::Ui) {
        let mut edit = self.name_edit;
        let actions = saved_filter_ui::active_card(
            ui,
            &mut self.water,
            &mut self.filter_name_entry,
            &mut edit,
            &self.filter_selection,
        );
        self.name_edit = edit;
        self.apply_saved_filter_actions(actions);
        self.trail_row(ui);
    }

    fn query_panel(&mut self, ui: &mut egui::Ui) {
        let query = self.query.clone();
        let active_group = self.active_group.clone();
        let mut actions = Vec::new();
        let before = self.tag_entry.clone();
        let commanded_focus = std::mem::take(&mut self.focus_tag_entry);
        let slash_focus = !self.guide.is_open()
            && ui.ctx().memory(|memory| memory.top_modal_layer().is_none())
            && !ui.ctx().text_edit_focused()
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Slash));
        let focus_entry = commanded_focus || slash_focus;
        let entry_id = ui.make_persistent_id("tag-entry");
        if slash_focus {
            discard_text(ui, "/");
        }
        let seeded_entry = !focus_entry && self.seed_tag_entry(ui);
        if focus_entry || seeded_entry {
            ui.memory_mut(|mem| mem.request_focus(entry_id));
        }
        let owns_completion_keys = !self.guide.is_open()
            && ui.ctx().memory(|memory| memory.top_modal_layer().is_none())
            && ui.memory(|memory| memory.has_focus(entry_id));
        let completion_active = self.query_completion.has_choices(|_| true);
        let completion_cycle = self
            .query_completion
            .take_cycle(ui, owns_completion_keys, |_| true);
        let enter = owns_completion_keys
            && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let text = egui::TextEdit::singleline(&mut self.tag_entry)
            .id(entry_id)
            .lock_focus(completion_active)
            .hint_text("add tag to selected group…")
            .desired_width(ui.available_width());
        let mut output = ui.scope(|ui| {
            ui.set_min_height(20.0);
            text.show(ui)
        });
        let entry = output.inner.response.clone();
        crate::witness::response(ui, abv_contract::Target::TagEntry, &entry);
        if seeded_entry {
            let tail = egui::text::CCursor::new(self.tag_entry.chars().count());
            output
                .inner
                .state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(tail)));
            output.inner.state.store(ui.ctx(), entry.id);
        }
        if let Some(wake) = chrome::text_wake(ui, &entry, &before, &self.tag_entry) {
            self.water.text(wake);
        }
        self.sync_pattern_demand(&query);
        self.pattern_entry_feedback(ui);
        let accepted_completion = self.autocomplete(ui, completion_cycle, enter);
        if !accepted_completion && enter && (entry.has_focus() || entry.lost_focus()) {
            self.commit_tag_entry();
        }
        ui.add_space(5.0);
        if query.is_empty() {
            let _empty = ui.label(chrome::muted("neutral query"));
        }
        let index = &self.index;
        let kinds = &mut self.tag_kinds;
        let status = &mut self.status;
        render_query_tree(
            ui,
            &mut self.water,
            query.root(),
            &active_group,
            &mut actions,
            &self.pattern_memo,
            &mut |atom| atom_kind(index, kinds, status, atom),
        );
        ui.add_space(5.0);
        let _active = ui.horizontal_wrapped(|ui| {
            let add = controls::symbol(ui, &mut self.water, chrome::Symbol::Add)
                .on_hover_text("add group");
            if add.clicked() {
                actions.push(QueryAction::AddGroup { op: BoolOp::And });
            }
        });
        self.apply_query_actions(actions);
    }

    fn seed_tag_entry(&mut self, ui: &mut egui::Ui) -> bool {
        if self.guide.is_open()
            || self.viewer_post.is_some()
            || self.tag_menu.is_open()
            || ui.ctx().text_edit_focused()
            || ui.ctx().memory(|memory| memory.top_modal_layer().is_some())
        {
            return false;
        }
        let seed = ui.input_mut(|input| {
            if input.modifiers.ctrl || input.modifiers.command || input.modifiers.alt {
                return None;
            }
            let index = input.events.iter().position(
                |event| matches!(event, egui::Event::Text(text) if tag_seed(text).is_some()),
            )?;
            match input.events.remove(index) {
                egui::Event::Text(text) => tag_seed(&text),
                _ => None,
            }
        });
        let Some(seed) = seed else {
            return false;
        };
        self.tag_entry.push_str(&seed);
        true
    }

    fn gallery_panel(&mut self, ui: &mut egui::Ui) {
        let _view = ui.horizontal_wrapped(|ui| {
            let _label = ui.label(chrome::eyebrow("VIEW"));
            for topology in GalleryTopology::ALL {
                let button = controls::plate(ui, topology.label(), self.gallery == topology);
                if button.clicked() && self.gallery != topology {
                    self.remember_hit();
                    self.gallery = topology;
                    self.reset_retrieval_horizon();
                    self.thwack_pending = true;
                    let _restored = self.restore_hit();
                    self.inscribe_durable_state();
                    self.strike(false, 0);
                }
            }
        });
        let _sort = ui.horizontal_wrapped(|ui| {
            let _label = ui.label(chrome::eyebrow("SORT"));
            for sort in Sort::ALL {
                let button = controls::plate(ui, sort.label(), self.sort == sort);
                crate::witness_anchor!(
                    ui,
                    abv_contract::Target::Sort(match sort {
                        Sort::Newest => abv_contract::Sort::Newest,
                        Sort::Score => abv_contract::Sort::Score,
                        Sort::FavCount => abv_contract::Sort::FavCount,
                    }),
                    button.interact_rect
                );
                if button.clicked() && self.sort != sort {
                    self.remember_hit();
                    self.sort = sort;
                    self.reset_retrieval_horizon();
                    self.thwack_pending = true;
                    let _restored = self.restore_hit();
                    self.inscribe_durable_state();
                    // Keep the current tiles up; the strike reorders them in
                    // place when its result lands (and thwacks by how much the
                    // reorder shifts), rather than blanking first.
                    self.strike(true, AUTO_WARM_PAGES);
                }
            }
        });
        self.date_range_panel(ui);
        let _row = ui.horizontal(|ui| {
            let _label = ui.label(chrome::eyebrow("IMAGES/ROW"));
            let _value = ui.label(chrome::muted(format!("{}", self.images_per_row)));
        });
        let rail = chrome::rail_u16(
            ui,
            &mut self.images_per_row,
            MIN_IMAGES_PER_ROW..=MAX_IMAGES_PER_ROW,
        );
        crate::witness::response(ui, abv_contract::Target::ImagesPerRow, &rail);
        self.water.rail(&rail);
        if rail.changed() {
            self.advance_thumb_epoch();
            self.inscribe_durable_state();
        }
        let prefetch =
            chrome::Checkbox::new(&mut self.prefetch_on_hover, PREFETCH_SETTING.name()).show(ui);
        self.water.checkbox(&prefetch);
        if prefetch.changed() {
            self.inscribe_durable_state();
        }
    }

    fn date_range_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(2.0);
        let _title = ui.label(chrome::eyebrow("DATE RANGE"));
        let mut next = self.date_range;
        next.first = self.date_bound(ui, abv_contract::DateBound::From, "FROM", next.first);
        next.last = self.date_bound(ui, abv_contract::DateBound::Until, "UNTIL", next.last);
        if clean_dates(next) != self.date_range {
            self.install_dates(next);
        }
    }

    fn date_bound(
        &mut self,
        ui: &mut egui::Ui,
        bound: abv_contract::DateBound,
        label: &'static str,
        value: Option<CreatedDay>,
    ) -> Option<CreatedDay> {
        let armed = value.is_some();
        let mut day = value.unwrap_or_else(CreatedDay::today_utc);
        let mut next = value;
        let _row = ui.horizontal_top(|ui| {
            let width = (ui.available_width() - 38.0).max(chrome::DateReels::ALL.minimum_width());
            let year = CreatedDay::today_utc().ymd().0 + 1;
            let spool = chrome::DateSpool::new(&mut day, 2005..=year)
                .label(label)
                .width(width)
                .loaded(armed)
                .show(ui, ("date", bound));
            self.water.date_spool(&spool);
            if spool.changed() {
                next = Some(day);
            }

            let (symbol, hint) = if armed {
                (chrome::Symbol::Remove, "clear date bound")
            } else {
                (chrome::Symbol::Add, "arm date bound at today")
            };
            let lever = controls::symbol(ui, &mut self.water, symbol).on_hover_text(hint);
            crate::witness_anchor!(
                ui,
                abv_contract::Target::DateLever(bound),
                lever.interact_rect
            );
            if lever.clicked() {
                next = (!armed).then_some(day);
            }
        });
        next
    }

    fn filter_library_panel(&mut self, ui: &mut egui::Ui) {
        let mut shelf_edit = self.shelf_edit.take();
        let mut entry_edit = self.entry_edit.take();
        let actions = saved_filter_ui::library(
            ui,
            &mut self.water,
            &self.filter_selection,
            &self.filters,
            &mut shelf_edit,
            &mut entry_edit,
        );
        self.shelf_edit = shelf_edit;
        self.entry_edit = entry_edit;
        self.apply_saved_filter_actions(actions);
    }

    fn index_status_panel(&mut self, ui: &mut egui::Ui) {
        let mut active = self.valve().active();
        let mirror = ui
            .add_enabled_ui(!self.index.sealed(), |ui| {
                chrome::Checkbox::new(&mut active, MIRROR_SETTING.name()).show(ui)
            })
            .inner;
        self.water.checkbox(&mirror);
        if mirror.changed() {
            self.command_mirror_policy(if active {
                MirrorPolicy::Active
            } else {
                MirrorPolicy::Paused
            });
            self.inscribe_durable_state();
        }
        let _contract = chrome::note(
            ui,
            "persistent full Danbooru mirror · anonymous read-only · stops with abv",
        );
        for line in [
            format!(
                "mirror: {}",
                valve_status(&self.index, self.valve(), "active")
            ),
            format!("status: {}", self.status),
            format!("cache: {}", self.cache_status),
            format!("warm: {}", self.warm_status),
            format!("crawl: {}", self.crawl_status),
            format!("families: {}", self.kin_status),
            format!("build: {}", env!("CARGO_PKG_VERSION")),
            format!("data: {}", self.paths.local_data.display()),
            format!("index: {}", self.index.path().display()),
        ]
        .into_iter()
        .chain(self.strands.iter().map(ToString::to_string))
        {
            let _line = chrome::note(ui, line);
        }
    }

    fn ui_panel(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let dry = self.water_mode == WaterMode::Dry;
        let wet = self.water_mode == WaterMode::Wet;
        let really = self.water_mode == WaterMode::ReallyWet;
        let _wet = ui.horizontal_wrapped(|ui| {
            let dry_btn =
                controls::plate(ui, "DRY", dry).on_hover_text("disable the water shader entirely");
            crate::witness_anchor!(
                ui,
                abv_contract::Target::Water(abv_contract::Water::Dry),
                dry_btn.interact_rect
            );
            if dry_btn.clicked() && !dry {
                self.water_mode = WaterMode::Dry;
                changed = true;
            }
            let wet_btn = controls::plate(ui, "WET", wet)
                .on_hover_text("enable water, refraction, and veil shaders");
            crate::witness_anchor!(
                ui,
                abv_contract::Target::Water(abv_contract::Water::Wet),
                wet_btn.interact_rect
            );
            if wet_btn.clicked() && !wet {
                self.water_mode = WaterMode::Wet;
                changed = true;
            }
            let really_btn = controls::plate(ui, "REALLY WET", really)
                .on_hover_text("stronger, slower, wetter water");
            crate::witness_anchor!(
                ui,
                abv_contract::Target::Water(abv_contract::Water::ReallyWet),
                really_btn.interact_rect
            );
            if really_btn.clicked() && !really {
                self.water_mode = WaterMode::ReallyWet;
                changed = true;
            }
        });
        if changed {
            self.inscribe_durable_state();
            ui.ctx().request_repaint();
        }
    }

    fn apply_saved_filter_actions(&mut self, actions: Vec<SavedFilterAction>) {
        for action in actions {
            match action {
                SavedFilterAction::New => self.new_filter(),
                SavedFilterAction::Save => self.save_current_filter(),
                SavedFilterAction::BeginNameEdit => self.begin_name_edit(),
                SavedFilterAction::Rename => self.rename_filter(),
                SavedFilterAction::Load(filter) => self.load_filter(filter),
                SavedFilterAction::LoadLocalFavorites => self.load_local_favorites(),
                SavedFilterAction::Clone(name) => self.clone_filter(&name),
                SavedFilterAction::Delete(name) => self.delete_filter(&name),
                SavedFilterAction::RenameEntry { from, to } => {
                    let _renamed = self.rename_filter_to(&from, to);
                }
                SavedFilterAction::Moor { name, berth } => {
                    self.filters.moor(&name, &berth);
                    self.inscribe_durable_state();
                }
                SavedFilterAction::MoorShelf { shelf, berth } => {
                    self.filters.moor_shelf(shelf, berth);
                    self.shelf_edit = None;
                    self.inscribe_durable_state();
                }
                SavedFilterAction::NewShelf => {
                    self.filters.add_shelf();
                    self.inscribe_durable_state();
                }
                SavedFilterAction::ToggleShelf(shelf) => {
                    self.filters.toggle_shelf(shelf);
                    self.inscribe_durable_state();
                }
                SavedFilterAction::ScuttleShelf(shelf) => {
                    self.filters.scuttle_shelf(shelf);
                    self.shelf_edit = None;
                    self.inscribe_durable_state();
                }
                SavedFilterAction::BeginShelfRename(shelf) => {
                    let name = self
                        .filters
                        .shelves
                        .get(shelf)
                        .map(|rack| rack.name.clone())
                        .unwrap_or_default();
                    self.shelf_edit = Some(ShelfEdit {
                        shelf,
                        name,
                        focus: true,
                    });
                }
                SavedFilterAction::CommitShelfRename => {
                    if let Some(edit) = self.shelf_edit.take() {
                        if self.filters.rename_shelf(edit.shelf, &edit.name) {
                            self.inscribe_durable_state();
                        } else {
                            self.status = format!("folder `{}` already exists", edit.name.trim());
                        }
                    }
                }
            }
        }
    }

    fn commit_tag_entry(&mut self) {
        let terms = match Query::parse_terms(&self.tag_entry) {
            Ok(terms) => terms,
            Err(fault) => {
                self.tag_entry_fault = Some(fault);
                return;
            }
        };
        if terms.is_empty() {
            return;
        }
        let mut query = self.query.clone();
        for term in terms {
            let _inserted = query.push_atom(&self.active_group, term.atom, term.polarity);
        }
        self.tag_entry.clear();
        self.tag_entry_fault = None;
        self.install_query(query);
    }

    fn sync_pattern_demand(&mut self, query: &Query) {
        self.tag_entry_fault = Query::parse_terms(&self.tag_entry).err();
        let mut demand = query.tag_patterns();
        if let Some(Ok(pattern)) = active_pattern(&self.tag_entry) {
            let _inserted = demand.insert(pattern);
        }
        let demand = demand.into_iter().collect::<Vec<_>>();
        if demand == self.pattern_demand {
            return;
        }
        let serial = self.pattern_serial.saturating_add(1);
        if demand.is_empty() {
            self.pattern_memo.clear();
            self.pattern_demand.clear();
            self.pattern_serial = serial;
            return;
        }
        if let Err(err) = self.worker.send(Command::ResolvePatterns {
            serial,
            patterns: demand.clone(),
        }) {
            self.status = format!("{err:#}");
        } else {
            self.pattern_demand.clone_from(&demand);
            self.pattern_serial = serial;
        }
    }

    fn pattern_entry_feedback(&self, ui: &mut egui::Ui) {
        if let Some(fault) = &self.tag_entry_fault {
            let _fault = ui.label(egui::RichText::new(fault.to_string()).color(chrome::HOT));
            return;
        }
        let Some(Ok(pattern)) = active_pattern(&self.tag_entry) else {
            return;
        };
        let text = self.pattern_memo.get(&pattern).map_or_else(
            || "matching known regular tags…".to_owned(),
            |matches| format!("{} known regular tags", matches.len()),
        );
        let count = ui.label(chrome::muted(text));
        let _count = pattern_hover(count, self.pattern_memo.get(&pattern).map(Vec::as_slice));
    }

    fn apply_query_actions(&mut self, actions: Vec<QueryAction>) {
        for action in actions {
            self.apply_query_action(action);
        }
    }

    fn apply_query_action(&mut self, action: QueryAction) {
        match action {
            QueryAction::Select { path, rect } => {
                let path = self.query.clamp_group_path(&path);
                if self.active_group != path {
                    self.active_group = path;
                    self.water.select(rect);
                    self.sync_active_filter();
                    self.inscribe_durable_state();
                }
            }
            QueryAction::SetOp { path, op } => {
                let mut query = self.query.clone();
                if query.set_group_op(&path, op) {
                    self.install_query(query);
                }
            }
            QueryAction::ToggleNot { path } => {
                let mut query = self.query.clone();
                if query.toggle_not(&path) {
                    self.install_query(query);
                }
            }
            QueryAction::RemoveChild { parent, child } => {
                let mut query = self.query.clone();
                if query.remove_child(&parent, child) {
                    self.install_query_at(query, parent);
                }
            }
            QueryAction::MoveAtom {
                parent,
                child,
                target,
                rect,
            } => {
                let mut query = self.query.clone();
                if let Some(target) = query.move_atom(&parent, child, &target) {
                    self.water.bump(rect);
                    self.install_query_at(query, target);
                }
            }
            QueryAction::AddGroup { op } => {
                if self.active_group.len() >= MAX_GROUP_DEPTH {
                    self.status = format!("group nesting is capped at {MAX_GROUP_DEPTH}");
                    return;
                }
                let mut query = self.query.clone();
                if let Some(path) = query.push_group(&self.active_group, op) {
                    self.install_query_at(query, path);
                }
            }
        }
    }
}

fn discard_text(ui: &mut egui::Ui, text: &str) {
    ui.input_mut(|input| {
        if let Some(index) = input
            .events
            .iter()
            .position(|event| matches!(event, egui::Event::Text(found) if found == text))
        {
            let _discarded = input.events.remove(index);
        }
    });
}

fn tag_seed(text: &str) -> Option<String> {
    let seed = text
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    seed.chars().any(|ch| !ch.is_whitespace()).then_some(seed)
}
