//! How the workbench moves between places: filter-library loads, pivots, and
//! walks along the trail, whose crumbs fill the active filter panel.

use super::*;
use crate::trail::Cairn;

impl Bayonet {
    pub(super) fn load_filter(&mut self, filter: SavedFilter) {
        self.status = format!("active filter `{}`", filter.name);
        self.embark(
            FilterSelection::Saved { name: filter.name },
            filter.query,
            None,
        );
    }

    pub(super) fn load_local_favorites(&mut self) {
        "active filter `favorites`".clone_into(&mut self.status);
        self.embark(FilterSelection::LocalFavorites, Query::default(), None);
    }

    pub(super) fn new_filter(&mut self) {
        "new unsaved filter".clone_into(&mut self.status);
        self.embark(FilterSelection::Scratch, Query::default(), None);
    }

    pub(super) fn clone_filter(&mut self, name: &FilterName) {
        let Some(filter) = self.filters.get(name).cloned() else {
            return;
        };
        let source = filter.name.clone();
        let name = self.filters.spare_named(&source);
        self.filters.adopt_beside(
            &source,
            SavedFilter::new(name.clone(), filter.query.clone()),
        );
        self.status = format!("cloned filter `{name}`");
        self.embark(FilterSelection::Saved { name }, filter.query, None);
    }

    /// Shows `tag` alone under the query's rating constraint, standing on
    /// `source`, the post that bears it.
    pub(super) fn pivot(&mut self, tag: Tag, source: PostId) {
        let query = self.query.pivot(tag.clone());
        self.status = format!("showing `{tag}` alone");
        self.embark(FilterSelection::Scratch, query, Some(source));
        // The palette's tile belongs to the results just replaced.
        self.close_tag_menu();
    }

    /// Walks the trail to `to`, back to the result last left there. A saved
    /// filter shows its present query; a vanished one, the query it last showed.
    pub(super) fn retrace(&mut self, to: CairnId) {
        let foothold = self.foothold();
        let cairn = self.trail.visit(to, foothold);
        self.status = format!("showing `{}`", cairn.label());
        let (filter, query, anchor) = (cairn.filter.clone(), cairn.query.clone(), cairn.anchor);
        let (filter, query) = match filter {
            FilterSelection::Saved { name } => match self.filters.get(&name) {
                Some(saved) => (FilterSelection::Saved { name }, saved.query.clone()),
                None => (FilterSelection::Scratch, query),
            },
            filter => (filter, query),
        };
        self.occupy(filter, query, anchor);
    }

    /// The mouse's back and forward buttons, routed like their keys.
    pub(super) fn thumb_dispatch(
        &self,
        ctx: &egui::Context,
    ) -> Option<CommandDispatch<'static, Edict>> {
        let edict = ctx.input(|input| {
            [
                (egui::PointerButton::Extra1, Edict::Back),
                (egui::PointerButton::Extra2, Edict::Forward),
            ]
            .into_iter()
            .find_map(|(button, edict)| input.pointer.button_pressed(button).then_some(edict))
        })?;
        match self.edict_status(edict) {
            CommandStatus::Enabled => Some(CommandDispatch::Invoke(edict)),
            CommandStatus::Disabled(reason) => Some(CommandDispatch::Refused {
                command: edict,
                reason,
            }),
            CommandStatus::Hidden => None,
        }
    }

    /// The result the user stands on: the viewer's, the tag palette's, or the
    /// first of the gallery's middle visible row.
    pub(super) fn foothold(&self) -> Option<PostId> {
        if self.viewer_post.is_some() {
            self.gallery_slot()
                .and_then(|slot| self.hit.posts.get(slot))
                .map(|post| post.id)
        } else {
            self.tag_menu.post_id().or(self.gallery_focus)
        }
    }

    /// Leaves a cairn where the user stands and shows `filter` with `query`,
    /// standing on `anchor`.
    fn embark(&mut self, filter: FilterSelection, query: Query, anchor: Option<PostId>) {
        let foothold = self.foothold();
        self.trail.push(foothold, &filter, &query, anchor);
        self.occupy(filter, query, anchor);
    }

    /// Shows `filter` with `query` and stands the open surface on `anchor`: the
    /// viewer turns to it, and the gallery centers it once its results land.
    fn occupy(&mut self, filter: FilterSelection, query: Query, anchor: Option<PostId>) {
        let favorites = filter == FilterSelection::LocalFavorites;
        self.filter_selection = filter;
        self.filter_name_entry.clear();
        self.name_edit = NameEdit::Idle;
        self.install_query_at(query, Vec::new());
        if favorites {
            // The local bitmap is authoritative and already resident: stale
            // non-favorites have no excuse to survive until the worker replies.
            self.hit
                .posts
                .retain(|post| self.local_favorites.contains(post.id));
        }
        let Some(anchor) = anchor else {
            return;
        };
        let Some(viewing) = self.viewer_post.as_ref().map(|post| post.id) else {
            self.gallery_center = Some(anchor);
            return;
        };
        if viewing != anchor {
            match self.index.post(anchor) {
                Ok(Some(post)) => self.open_full(&post),
                Ok(None) => return,
                Err(error) => {
                    self.status = format!("open image #{anchor}: {error:#}");
                    return;
                }
            }
        }
        self.viewer_gallery_anchor = Some(anchor);
        self.viewer_result_seam = None;
        self.reseat = Some(self.live_hit_key());
    }

    /// The crumbs from the trail's root to here, then, dimmed, those forward
    /// retraces; a fork mark beside a crumb lists its other branches.
    pub(super) fn trail_row(&mut self, ui: &mut egui::Ui) {
        let path = self.trail.path();
        let ahead: Vec<_> = self.trail.ahead().collect();
        if path.len() + ahead.len() < 2 {
            return;
        }
        let here = self.trail.here();
        let mut visit = None;
        ui.add_space(4.0);
        let _row = ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for (step, id) in path.iter().chain(&ahead).copied().enumerate() {
                if step > 0 {
                    let _joint = ui.label(chrome::muted("›"));
                }
                let cairn = self.trail.cairn(id);
                let label = crumb(cairn);
                let label = if step < path.len() {
                    egui::RichText::new(label)
                } else {
                    chrome::muted(label)
                };
                let response = ui
                    .selectable_label(id == here, label)
                    .on_hover_text(gist(cairn));
                if chrome::hover_started(ui, &response) {
                    self.water.bump(response.rect);
                }
                if response.clicked() {
                    visit = Some(id);
                }
                let branches = self.trail.branches(id);
                if branches.len() > 1 {
                    let fork = controls::symbol_sized(
                        ui,
                        &mut self.water,
                        chrome::Symbol::Expand,
                        chrome::MechanismSize::Small,
                    )
                    .on_hover_text("other branches");
                    let _branches = egui::Popup::menu(&fork).show(|ui| {
                        for branch in branches {
                            let cairn = self.trail.cairn(branch);
                            if ui
                                .selectable_label(branch == here, crumb(cairn))
                                .on_hover_text(gist(cairn))
                                .clicked()
                            {
                                visit = Some(branch);
                            }
                        }
                    });
                }
            }
        });
        if let Some(id) = visit.filter(|&id| id != here) {
            self.retrace(id);
        }
    }
}

/// A cairn's label, elided so one crumb cannot swallow the row.
fn crumb(cairn: &Cairn) -> String {
    const CHARS: usize = 24;
    let label = cairn.label();
    match label.char_indices().nth(CHARS) {
        Some((cut, _)) => format!("{}…", &label[..cut]),
        None => label,
    }
}

/// What a cairn's place shows, in full.
fn gist(cairn: &Cairn) -> String {
    let text = cairn.query.to_text();
    if text.is_empty() { cairn.label() } else { text }
}
