use super::loupe::Easel;
use super::*;

const GUTTER: f32 = 8.0;
const FULL_FADE: Duration = Duration::from_millis(50);
const NETWORK_TEXT_DWELL: Duration = Duration::from_millis(50);
const TREE_TILE: f32 = 124.0;
const TREE_GAP_X: f32 = 22.0;
const TREE_GAP_Y: f32 = 46.0;
pub(super) const TREE_ZOOM_DEFAULT: f32 = 2.0;
const TREE_ZOOM_MIN: f32 = 0.75;
const TREE_ZOOM_MAX: f32 = 4.0;
const TREE_ZOOM_RATE: f32 = 0.0025;
const KIN_DRAG_COMMIT: f32 = 72.0;
const KIN_DRAG_VALID_CEIL: f32 = 120.0;
const KIN_DRAG_BLOCKED_CEIL: f32 = 22.0;
const KIN_SPRING_OMEGA: f32 = 24.0;
const KIN_SPRING_ZETA: f32 = 0.58;
const VIEWER_RECOIL: f32 = 0.03;
const VIEWER_ID: &str = "full-viewer";
const FULL_RECENT_CAPACITY: usize = 5;
/// Content inset which leaves roughly eight visible points after egui's
/// six-point window frame margin is added.
pub(super) const VIEWER_FIT_MARGIN: f32 = 14.0;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct KinDrag {
    travel: egui::Vec2,
    offset: egui::Vec2,
    recoil: Option<Recoil>,
}

#[derive(Clone, Copy, Debug)]
struct Recoil {
    born: Instant,
    origin: egui::Vec2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FullWait {
    LocalDecode,
    NetworkFetch { born: Instant },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ViewerAction {
    Copy,
    Save,
    Favorite,
    Tree,
    Tags,
    Kin(KinStep),
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(super) enum KinStep {
    Previous,
    Parent,
    Children,
    Next,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ViewerMotion {
    Result(ResultMotion),
    Kin(KinStep),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SeamPassage {
    Ordinary,
    Walled,
    Exit(PostId),
}

impl KinStep {
    const fn control(self) -> abv_contract::ViewerControl {
        match self {
            Self::Previous => abv_contract::ViewerControl::Previous,
            Self::Parent => abv_contract::ViewerControl::Parent,
            Self::Children => abv_contract::ViewerControl::Children,
            Self::Next => abv_contract::ViewerControl::Next,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct KinNav {
    passages: [bool; 4],
    present: bool,
}

impl KinNav {
    fn allows(self, step: KinStep) -> bool {
        self.passages[step as usize]
    }
}

impl ResultSeam {
    fn capture(posts: &[PostRecord], origin: PostId, slot: usize) -> Self {
        let left = std::array::from_fn(|offset| {
            slot.checked_sub(offset + 1)
                .and_then(|target| posts.get(target))
                .map(|post| post.id)
        });
        let right = std::array::from_fn(|offset| {
            slot.checked_add(offset + 1)
                .and_then(|target| posts.get(target))
                .map(|post| post.id)
        });
        Self {
            origin,
            left,
            right,
        }
    }

    const fn ray(self, direction: ResultDirection) -> [Option<PostId>; VIEWER_PREFETCH_LOOKAHEAD] {
        match direction {
            ResultDirection::Left => self.left,
            ResultDirection::Right => self.right,
        }
    }
}

pub(super) fn layer() -> egui::LayerId {
    egui::LayerId::new(egui::Order::Middle, egui::Id::new(VIEWER_ID))
}

fn obscured(ctx: &egui::Context) -> bool {
    ctx.memory(egui::Memory::top_modal_layer)
        .is_some_and(|top| top != layer())
}

fn lateral_result_motion(
    input: &egui::InputState,
    modifiers: egui::Modifiers,
) -> Option<ResultMotion> {
    [
        (egui::Key::ArrowLeft, ResultMotion::Previous),
        (egui::Key::ArrowRight, ResultMotion::Next),
    ]
    .into_iter()
    .find_map(|(key, motion)| exact_key_pressed(input, modifiers, key).then_some(motion))
}

fn kin_motion(input: &egui::InputState, lateral: egui::Modifiers) -> Option<KinStep> {
    [
        (egui::Modifiers::NONE, egui::Key::ArrowUp, KinStep::Parent),
        (
            egui::Modifiers::NONE,
            egui::Key::ArrowDown,
            KinStep::Children,
        ),
        (lateral, egui::Key::ArrowLeft, KinStep::Previous),
        (lateral, egui::Key::ArrowRight, KinStep::Next),
    ]
    .into_iter()
    .find_map(|(modifiers, key, motion)| exact_key_pressed(input, modifiers, key).then_some(motion))
}

fn viewer_motion(input: &egui::InputState, view: ViewerView) -> Option<ViewerMotion> {
    let (result_modifiers, kin_modifiers) = match view {
        ViewerView::Image => (egui::Modifiers::NONE, egui::Modifiers::ALT),
        ViewerView::Tree => (egui::Modifiers::ALT, egui::Modifiers::NONE),
    };
    lateral_result_motion(input, result_modifiers)
        .map(ViewerMotion::Result)
        .or_else(|| kin_motion(input, kin_modifiers).map(ViewerMotion::Kin))
}

fn record_control(ui: &egui::Ui, control: abv_contract::ViewerControl, response: &egui::Response) {
    crate::witness::response(ui, abv_contract::Target::ViewerControl(control), response);
}

fn viewer_title_bar(
    ui: &mut egui::Ui,
    water: &mut brass_poolrooms::water::Surface,
    post: &PostRecord,
    favorite: bool,
    tags_open: bool,
    view: ViewerView,
    kin: KinNav,
    save: CommandStatus<'static>,
    copy: CommandStatus<'static>,
    scale: Option<f32>,
) -> Vec<ViewerAction> {
    let mut actions = Vec::new();
    let _bar = egui::Frame::new()
        .fill(chrome::RAISED)
        .stroke(egui::Stroke::new(1.0_f32, chrome::EDGE))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let _row = ui.horizontal(|ui| {
                // The row is as tall as its controls from the start, so the
                // link ahead of them centers on the line the tally does.
                ui.set_min_height(chrome::MechanismSize::Medium.side());
                let link = ui.hyperlink_to(
                    chrome::TypeRole::Label.text(viewer_id_date(post)).strong(),
                    crate::booru::post_url(post.id),
                );
                crate::witness_anchor!(
                    ui,
                    abv_contract::Target::DanbooruLink(post.id.0),
                    link.interact_rect
                );
                record_control(ui, abv_contract::ViewerControl::Danbooru, &link);
                let _link = link.on_hover_text("open on Danbooru");
                let _actions =
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = controls::symbol_sized(
                            ui,
                            water,
                            chrome::Symbol::Remove,
                            chrome::MechanismSize::Medium,
                        );
                        record_control(ui, abv_contract::ViewerControl::Close, &close);
                        if close.on_hover_text("close").clicked() {
                            actions.push(ViewerAction::Close);
                        }
                        let favorite_control = chrome::Monoglyph::symbol(chrome::Symbol::Heart)
                            .finish(if favorite {
                                chrome::MonoglyphFinish::Love
                            } else {
                                chrome::MonoglyphFinish::BrightCut
                            })
                            .size(chrome::MechanismSize::Medium)
                            .struck(
                                commands::canon()
                                    .take_routed(Edict::ToggleViewerFavorite, ui.ctx()),
                            )
                            .show(ui);
                        water.monoglyph(&favorite_control);
                        record_control(
                            ui,
                            abv_contract::ViewerControl::Favorite,
                            &favorite_control,
                        );
                        if favorite_control
                            .on_hover_text(if favorite {
                                "remove local favorite"
                            } else {
                                "add local favorite"
                            })
                            .clicked()
                        {
                            actions.push(ViewerAction::Favorite);
                        }
                        if edict_plate(
                            ui,
                            Edict::SaveViewerImage,
                            save,
                            abv_contract::ViewerControl::Save,
                        ) {
                            actions.push(ViewerAction::Save);
                        }
                        if edict_plate(
                            ui,
                            Edict::CopyViewerImage,
                            copy,
                            abv_contract::ViewerControl::Copy,
                        ) {
                            actions.push(ViewerAction::Copy);
                        }
                        if view == ViewerView::Image {
                            let command = commands::canon().button_with(
                                Edict::ToggleViewerTags,
                                ui,
                                |button| {
                                    button.selected(tags_open).min_size(egui::vec2(24.0, 20.0))
                                },
                            );
                            let activated = command.clicked();
                            let response = command.into_response();
                            chrome::tension(ui, &response);
                            let response = response.on_hover_text(if tags_open {
                                "hide tags"
                            } else {
                                "show tags"
                            });
                            record_control(ui, abv_contract::ViewerControl::Tags, &response);
                            if activated {
                                actions.push(ViewerAction::Tags);
                            }
                        }
                        if view == ViewerView::Image && kin.present {
                            let command = commands::canon().button_with(
                                Edict::OpenViewerTree,
                                ui,
                                |button| button.min_size(egui::vec2(24.0, 20.0)),
                            );
                            let activated = command.clicked();
                            let response = command.into_response();
                            chrome::tension(ui, &response);
                            let response = response.on_hover_text("show family tree");
                            record_control(ui, abv_contract::ViewerControl::Tree, &response);
                            if activated {
                                actions.push(ViewerAction::Tree);
                            }
                        }
                        if kin.present {
                            for (step, help) in [
                                (KinStep::Next, "next"),
                                (KinStep::Children, "children"),
                                (KinStep::Parent, "parent"),
                                (KinStep::Previous, "previous"),
                            ] {
                                let response = kin_button(ui, step, kin.allows(step));
                                record_control(ui, step.control(), &response);
                                if response.on_hover_text(help).clicked() {
                                    actions.push(ViewerAction::Kin(step));
                                }
                            }
                        }
                        // The tally takes what the controls leave and elides
                        // rather than running beneath them.
                        let zoom = scale.map_or_else(String::new, |scale| {
                            format!("  zoom {:.0}%", scale * 100.0)
                        });
                        let _meta = ui.with_layout(
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        chrome::TypeRole::Label
                                            .text(format!(
                                                "score {}  fav {}{zoom}",
                                                post.score, post.favs
                                            ))
                                            .strong()
                                            .color(chrome::TEXT),
                                    )
                                    .truncate(),
                                )
                            },
                        );
                    });
            });
        });
    crate::witness_anchor!(ui, abv_contract::Target::ViewerToolbar, _bar.response.rect);
    actions
}

/// One viewer command plate, available exactly when its edict is; a disabled
/// plate explains itself on hover.
fn edict_plate(
    ui: &mut egui::Ui,
    edict: Edict,
    status: CommandStatus<'static>,
    control: abv_contract::ViewerControl,
) -> bool {
    let command = ui
        .add_enabled_ui(status == CommandStatus::Enabled, |ui| {
            commands::canon()
                .button_with(edict, ui, |button| button.min_size(egui::vec2(24.0, 20.0)))
        })
        .inner;
    let activated = command.clicked();
    let mut response = command.into_response();
    chrome::tension(ui, &response);
    if let CommandStatus::Disabled(reason) = status {
        response = response.on_disabled_hover_text(reason);
    }
    record_control(ui, control, &response);
    activated
}

/// Four congruent chevrons cut from one geometric die. Font arrows vary in
/// weight, baseline, and aperture; a painted primitive cannot drift apart.
fn kin_button(ui: &mut egui::Ui, step: KinStep, enabled: bool) -> egui::Response {
    let button = egui::Button::new("").min_size(egui::vec2(24.0, 20.0));
    let response = ui.add_enabled(enabled, button);
    chrome::tension(ui, &response);
    let direction = match step {
        KinStep::Previous => egui::vec2(-1.0, 0.0),
        KinStep::Parent => egui::vec2(0.0, -1.0),
        KinStep::Children => egui::vec2(0.0, 1.0),
        KinStep::Next => egui::vec2(1.0, 0.0),
    };
    let normal = egui::vec2(-direction.y, direction.x);
    let tip = response.rect.center() + direction * 3.8;
    let heel = response.rect.center() - direction * 2.8;
    let color = if !enabled {
        chrome::MUTED.gamma_multiply(0.42)
    } else if response.hovered() {
        chrome::HOT
    } else {
        chrome::TEXT
    };
    let stroke = egui::Stroke::new(1.35_f32, color);
    let _upper = ui
        .painter()
        .line_segment([heel + normal * 4.0, tip], stroke);
    let _lower = ui
        .painter()
        .line_segment([tip, heel - normal * 4.0], stroke);
    response
}

fn viewer_id_date(post: &PostRecord) -> String {
    let day = post.created_at.get(..10).unwrap_or("????-??-??");
    format!("#{}  {}", post.id, day)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ViewerGate {
    Fresh,
    Settling,
    Armed,
}

impl Bayonet {
    pub(super) fn restore_viewer(&mut self, session: Option<ViewerSession>) {
        let Some(session) = session else {
            return;
        };
        match self.index.post(session.post) {
            Ok(Some(post)) => {
                self.open_full(&post);
                self.viewer_gallery_anchor = Some(session.gallery_anchor);
                self.viewer_restore = (session.view == ViewerView::Tree).then_some(session);
                self.inscribe_session_state();
            }
            Ok(None) => {
                self.gallery_center = Some(session.gallery_anchor);
                self.status = format!("previous image #{} is no longer indexed", session.post);
                self.inscribe_session_state();
            }
            Err(error) => {
                self.gallery_center = Some(session.gallery_anchor);
                self.status = format!("restore image #{}: {error:#}", session.post);
                self.inscribe_session_state();
            }
        }
    }

    pub(super) fn viewer_session(&self) -> Option<ViewerSession> {
        if let Some(mut session) = self.viewer_restore {
            session.result_horizon = self.retrieval_horizon.max(self.hit.horizon);
            return Some(session);
        }
        let post = self.viewer_post.as_ref()?.id;
        let gallery_anchor = self.viewer_gallery_anchor.unwrap_or(post);
        let tree_focus = if self.viewer_view == ViewerView::Tree {
            self.viewer_family.as_ref().map(|tree| tree.focus)
        } else {
            None
        };
        Some(ViewerSession {
            post,
            gallery_anchor,
            view: self.viewer_view,
            tree_focus,
            result_horizon: self.retrieval_horizon.max(self.hit.horizon),
        })
    }

    pub(super) fn open_full(&mut self, post: &PostRecord) {
        self.viewer_restore = None;
        self.viewer_post = Some(post.clone());
        self.viewer_gallery_anchor = Some(post.id);
        self.viewer_result_seam = None;
        self.viewer_gate = ViewerGate::Fresh;
        self.viewer_view = ViewerView::Image;
        self.viewer_drag = KinDrag::default();
        self.set_loupe(None);
        self.viewer_recoil = None;
        self.viewer_tree_zoom = TREE_ZOOM_DEFAULT;
        self.viewer_tree_pan = egui::Vec2::ZERO;
        self.viewer_tree_fresh = true;
        self.viewer_family = None;
        self.viewer_tag_groups = None;
        self.family_water.reset();
        self.water.close_pond();
        let _old_fault = self.full_faults.remove(&post.id);
        let _old_fade = self.full_loaded_at.remove(&post.id);
        self.request_family(post.id);
        self.inscribe_session_state();
    }

    fn request_family(&mut self, id: PostId) {
        self.family_serial = self.family_serial.saturating_add(1);
        if let Err(err) = self.worker.send(Command::Family {
            serial: self.family_serial,
            id,
        }) {
            self.status = format!("{err:#}");
        }
    }

    /// Steps the viewer through the current result sequence. Residency is
    /// reconciled later in the frame so prepared successors survive promotion.
    fn navigate_result(&mut self, motion: ResultMotion) {
        let Some(slot) = self.gallery_slot() else {
            return;
        };
        let last = self.hit.posts.len().saturating_sub(1);
        let target = match self.seam_passage(motion) {
            SeamPassage::Exit(id) => {
                let Some(target) = self.hit.posts.iter().position(|post| post.id == id) else {
                    return;
                };
                target
            }
            SeamPassage::Walled => return,
            SeamPassage::Ordinary => match motion {
                ResultMotion::Previous => slot.saturating_sub(1),
                ResultMotion::Next => (slot + 1).min(last),
                ResultMotion::PreviousRow => slot.saturating_sub(self.gallery_columns),
                ResultMotion::NextRow => slot.saturating_add(self.gallery_columns).min(last),
                ResultMotion::First => 0,
            },
        };
        let post = self.hit.posts[target].clone();
        if self
            .viewer_post
            .as_ref()
            .is_some_and(|current| post.id == current.id)
        {
            return;
        }
        self.open_full(&post);
    }

    pub(super) fn gallery_slot(&self) -> Option<usize> {
        let current = self.viewer_post.as_ref()?.id;
        gallery_slot(&self.hit.posts, current, self.viewer_gallery_anchor)
    }

    fn seam_passage(&self, motion: ResultMotion) -> SeamPassage {
        let Some(current) = self.viewer_post.as_ref().map(|post| post.id) else {
            return SeamPassage::Ordinary;
        };
        let Some(seam) = self
            .viewer_result_seam
            .filter(|seam| seam.origin == current)
        else {
            return SeamPassage::Ordinary;
        };
        let target = match motion {
            ResultMotion::Previous => seam.left[0],
            ResultMotion::Next => seam.right[0],
            ResultMotion::PreviousRow | ResultMotion::NextRow | ResultMotion::First => {
                return SeamPassage::Ordinary;
            }
        };
        target.map_or(SeamPassage::Walled, SeamPassage::Exit)
    }

    fn can_navigate_result(&self, motion: ResultMotion) -> bool {
        match self.seam_passage(motion) {
            SeamPassage::Exit(id) => return self.hit.posts.iter().any(|post| post.id == id),
            SeamPassage::Walled => return false,
            SeamPassage::Ordinary => {}
        }
        let Some(slot) = self.gallery_slot() else {
            return false;
        };
        match motion {
            ResultMotion::Previous => slot > 0,
            ResultMotion::Next => slot + 1 < self.hit.posts.len(),
            ResultMotion::PreviousRow => slot >= self.gallery_columns,
            ResultMotion::NextRow => {
                slot.saturating_add(self.gallery_columns) < self.hit.posts.len()
            }
            ResultMotion::First => slot > 0,
        }
    }

    fn kin_nav(&self, id: PostId) -> KinNav {
        let Some(tree) = &self.viewer_family else {
            return KinNav::default();
        };
        let Some(node) = tree.node(id) else {
            return KinNav::default();
        };
        let peers = level_posts(tree, id);
        let lateral = peers.len() > 1;
        let root = id == tree.root;
        KinNav {
            passages: [
                lateral || root && self.can_navigate_result(ResultMotion::Previous),
                node.parent
                    .is_some_and(|parent| tree.post(parent).is_some()),
                node.children
                    .iter()
                    .any(|child| tree.post(*child).is_some()),
                lateral || root && self.can_navigate_result(ResultMotion::Next),
            ],
            present: tree.badge().is_some(),
        }
    }

    pub(super) fn open_family_tree(&mut self) -> bool {
        if self
            .viewer_family
            .as_ref()
            .and_then(FamilyTree::badge)
            .is_none()
        {
            return false;
        }
        let changed = self.viewer_view != ViewerView::Tree;
        if changed {
            self.family_water.reset();
        }
        self.viewer_view = ViewerView::Tree;
        self.viewer_tree_fresh = true;
        self.viewer_recoil = None;
        self.water.close_pond();
        if changed {
            self.inscribe_session_state();
        }
        true
    }

    fn rebuff_family_pullback(&mut self, ctx: &egui::Context, rect: egui::Rect) {
        self.viewer_recoil = Some(Instant::now());
        // The rejected pullback loads the image-wall spring and releases a
        // low-energy hull wave from the entire pond boundary.
        self.water.poke(rect, crate::water::Poke::ring(0.42));
        ctx.request_repaint();
    }

    fn viewer_recoil_scale(&mut self, ctx: &egui::Context) -> f32 {
        let Some(born) = self.viewer_recoil else {
            return 1.0;
        };
        let t = born.elapsed().as_secs_f32();
        if t >= 0.65 {
            self.viewer_recoil = None;
            return 1.0;
        }
        ctx.request_repaint_after(Duration::from_millis(8));
        1.0 - VIEWER_RECOIL * spring_recoil(t)
    }

    fn navigate_kin(&mut self, step: KinStep) {
        let Some(id) = self.viewer_post.as_ref().map(|post| post.id) else {
            return;
        };
        let root = self
            .viewer_family
            .as_ref()
            .is_some_and(|tree| id == tree.root);
        if self.step_kin(step) || !root {
            return;
        }
        match step {
            KinStep::Previous => self.navigate_result(ResultMotion::Previous),
            KinStep::Next => self.navigate_result(ResultMotion::Next),
            KinStep::Parent | KinStep::Children => {}
        }
    }

    fn step_kin(&mut self, step: KinStep) -> bool {
        let target = self.viewer_family.as_ref().and_then(|tree| {
            let id = self.viewer_post.as_ref()?.id;
            direct_kin_target(tree, id, step)
        });
        if let Some(post) = target {
            self.focus_family_post(post);
            true
        } else {
            false
        }
    }

    fn focus_family_post(&mut self, post: PostRecord) {
        self.viewer_post = Some(post.clone());
        self.viewer_result_seam = None;
        self.viewer_view = ViewerView::Image;
        self.viewer_drag = KinDrag::default();
        self.set_loupe(None);
        self.viewer_recoil = None;
        self.viewer_tag_groups = None;
        if let Some(tree) = &mut self.viewer_family {
            tree.focus = post.id;
        }
        self.water.close_pond();
        let _old_fault = self.full_faults.remove(&post.id);
        let _old_fade = self.full_loaded_at.remove(&post.id);
        self.inscribe_session_state();
    }

    fn select_tree_kin(&mut self, step: KinStep) {
        let Some(tree) = &mut self.viewer_family else {
            return;
        };
        let Some(target) = direct_kin_target(tree, tree.focus, step) else {
            return;
        };
        tree.focus = target.id;
        self.viewer_tree_fresh = true;
        self.inscribe_session_state();
    }

    fn promote_tree_focus(&mut self) {
        let post = self
            .viewer_family
            .as_ref()
            .and_then(|tree| tree.post(tree.focus))
            .cloned();
        if let Some(post) = post {
            self.focus_family_post(post);
        }
    }

    /// The full image is a plate held in a stiff cardinal gate. A valid drag
    /// follows the hand far enough to commit; an impossible drag loads a much
    /// stiffer spring and recoils instead of pretending the passage exists.
    fn drag_kin(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        nav: KinNav,
    ) -> (egui::Vec2, Option<KinStep>) {
        if response.drag_started() {
            self.viewer_drag = KinDrag::default();
        }
        let ending = response.drag_stopped();
        if response.dragged() || ending {
            if response.dragged() {
                self.viewer_drag.travel += response.drag_delta();
            }
            let raw = self.viewer_drag.travel;
            let step = drag_step(raw);
            let allowed = step.is_some_and(|step| nav.allows(step));
            let ceiling = if allowed {
                KIN_DRAG_VALID_CEIL
            } else {
                KIN_DRAG_BLOCKED_CEIL
            };
            self.viewer_drag.offset = rubber_vec(raw, ceiling);
            if ending {
                let commit = step.filter(|step| {
                    nav.allows(*step) && cardinal_extent(raw, *step) >= KIN_DRAG_COMMIT
                });
                if commit.is_some() {
                    self.viewer_drag = KinDrag::default();
                    return (egui::Vec2::ZERO, commit);
                }
                self.viewer_drag.recoil = Some(Recoil {
                    born: Instant::now(),
                    origin: self.viewer_drag.offset,
                });
                self.water
                    .touch(response.rect.center() + self.viewer_drag.offset);
            }
        } else if let Some(recoil) = self.viewer_drag.recoil {
            let t = recoil.born.elapsed().as_secs_f32();
            self.viewer_drag.offset = recoil.origin * spring_recoil(t);
            if self.viewer_drag.offset.length_sq() <= 0.01 || t >= 0.65 {
                self.viewer_drag = KinDrag::default();
            } else {
                ctx.request_repaint_after(Duration::from_millis(8));
            }
        }
        (self.viewer_drag.offset, None)
    }

    fn request_full(&mut self, ctx: &egui::Context, post: &PostRecord) {
        if self.full.contains_key(&post.id)
            || self.full_inflight.contains(&post.id)
            || self.full_faults.contains(&post.id)
        {
            return;
        }
        let Some(url) = post.viewer_url().map(ToOwned::to_owned) else {
            let _faulted = self.full_faults.insert(post.id);
            self.status = format!("#{id} has no viewable image URL", id = post.id);
            return;
        };
        let media_dir = self.paths.media_dir();
        let born = Instant::now();
        let wait = if crate::media::cached(&media_dir, post.id, &url) {
            FullWait::LocalDecode
        } else {
            FullWait::NetworkFetch { born }
        };
        let _old = self.full_wait.insert(post.id, wait);
        let _now_inflight = self.full_inflight.insert(post.id);
        if let Err(err) = self.worker.send(Command::FullBlade {
            id: post.id,
            url: Some(url),
            texture_bound: viewer_texture_bound(ctx),
        }) {
            let _was_inflight = self.full_inflight.remove(&post.id);
            let _was_waiting = self.full_wait.remove(&post.id);
            let _faulted = self.full_faults.insert(post.id);
            self.status = format!("{err:#}");
        }
    }

    fn prepare_viewer_wake(&mut self, ctx: &egui::Context) {
        let Some(current) = self.viewer_post.as_ref().map(|post| post.id) else {
            return;
        };
        self.touch_full_recent(current);
        let slot = self.gallery_slot();
        let bearing = self.result_wake.bearing();
        let targets = if !self.prefetch_on_hover {
            [None; VIEWER_PREFETCH_LOOKAHEAD]
        } else if let Some(seam) = self
            .viewer_result_seam
            .filter(|seam| seam.origin == current)
        {
            seam.ray(bearing)
        } else {
            std::array::from_fn(|offset| {
                let slot = slot?;
                let target = match bearing {
                    ResultDirection::Left => slot.checked_sub(offset + 1),
                    ResultDirection::Right => slot.checked_add(offset + 1),
                }?;
                self.hit.posts.get(target).map(|post| post.id)
            })
        };
        self.full_residency.clear();
        let _current = self.full_residency.insert(current);
        for id in targets.iter().flatten().copied() {
            let _successor = self.full_residency.insert(id);
        }
        let predicted = &self.full_residency;
        let recent = &self.full_recent;
        self.full
            .retain(|id, _| predicted.contains(id) || recent.contains(id));
        self.full_rgba
            .retain(|id, _| predicted.contains(id) || recent.contains(id));
        self.full_loaded_at
            .retain(|id, _| predicted.contains(id) || recent.contains(id));
        self.full_wait
            .retain(|id, _| predicted.contains(id) || recent.contains(id));
        self.full_faults
            .retain(|id| predicted.contains(id) || recent.contains(id));

        for id in targets.into_iter().flatten() {
            let candidate = self
                .hit
                .posts
                .iter()
                .find(|post| post.id == id)
                .and_then(|post| {
                    if self.full.contains_key(&post.id)
                        || self.full_inflight.contains(&post.id)
                        || self.full_faults.contains(&post.id)
                    {
                        return None;
                    }
                    Some((post.id, post.viewer_url()?.to_owned()))
                });
            if let Some((id, url)) = candidate {
                self.prepare_full(ctx, id, url);
            }
        }
    }

    fn touch_full_recent(&mut self, id: PostId) {
        if self.full_recent.back().copied() == Some(id) {
            return;
        }
        if let Some(slot) = self.full_recent.iter().position(|recent| *recent == id) {
            let _old_position = self.full_recent.remove(slot);
        }
        self.full_recent.push_back(id);
        if self.full_recent.len() > FULL_RECENT_CAPACITY {
            let _evicted = self.full_recent.pop_front();
        }
    }

    fn prepare_full(&mut self, ctx: &egui::Context, id: PostId, url: String) {
        let _marked = self.prefetched.insert(id);
        let _inflight = self.full_inflight.insert(id);
        if let Err(err) = self.worker.send(Command::FullBlade {
            id,
            url: Some(url),
            texture_bound: viewer_texture_bound(ctx),
        }) {
            let _unmarked = self.prefetched.remove(&id);
            let _was_inflight = self.full_inflight.remove(&id);
            self.status = format!("{err:#}");
        }
    }

    pub(super) fn toggle_viewer_favorite(&mut self, id: PostId) {
        if self.viewer_result_seam.is_none_or(|seam| seam.origin != id)
            && let Some(slot) = self.gallery_slot()
        {
            self.viewer_result_seam = Some(ResultSeam::capture(&self.hit.posts, id, slot));
        }
        self.toggle_local_favorite(id);
    }

    pub(super) fn full_frame(&mut self, ctx: &egui::Context) {
        let input_view = self.viewer_view;
        self.water
            .begin_pond(self.viewer_post.is_some() && input_view == ViewerView::Image);
        let inputs_blocked = self.guide.is_open() || obscured(ctx);
        if !inputs_blocked && self.viewer_post.is_some() && !ctx.text_edit_focused() {
            let motion = ctx.input(|input| viewer_motion(input, input_view));
            if let Some(ViewerMotion::Result(step)) = motion {
                if let Some(direction) = step.direction() {
                    self.result_wake.record(direction);
                }
                self.navigate_result(step);
            } else if input_view == ViewerView::Tree {
                if let Some(ViewerMotion::Kin(step)) = motion {
                    self.select_tree_kin(step);
                } else if ctx.input(|input| {
                    exact_key_pressed(input, egui::Modifiers::NONE, egui::Key::R)
                        || exact_key_pressed(input, egui::Modifiers::NONE, egui::Key::Enter)
                        || exact_key_pressed(input, egui::Modifiers::NONE, egui::Key::Escape)
                }) {
                    self.promote_tree_focus();
                }
            } else if let Some(ViewerMotion::Kin(step)) = motion {
                let _moved = self.step_kin(step);
            }
        }
        let Some(post) = self.viewer_post.clone() else {
            return;
        };
        if self.viewer_gate == ViewerGate::Fresh
            && let Some(focused) = ctx.memory(egui::Memory::focused)
        {
            ctx.memory_mut(|memory| memory.surrender_focus(focused));
        }
        ctx.memory_mut(|memory| memory.set_modal_layer(layer()));
        let _current = self.full_residency.insert(post.id);
        self.request_full(ctx, &post);
        self.prepare_viewer_wake(ctx);
        let mut close = false;
        let screen = ctx.content_rect();
        let view = self.viewer_view;
        let tags = self.viewer_tags_open && view == ViewerView::Image;
        let gutter = if tags { GUTTER } else { 0.0 };
        let drawer = if tags { TAG_MENU_WIDTH + gutter } else { 0.0 };
        let easel = Easel::new(
            &post,
            self.full.get(&post.id),
            self.full_rgba.get(&post.id),
            screen.size(),
            drawer,
            ctx.pixels_per_point(),
        );
        let image_box = match view {
            ViewerView::Image => {
                self.set_loupe(easel.settle(self.viewer_loupe));
                easel.view(self.viewer_loupe)
            }
            ViewerView::Tree => egui::vec2(screen.width() * 0.88, screen.height() * 0.82),
        };
        let body = egui::vec2(image_box.x + drawer, image_box.y + VIEWER_CHROME);
        let window_frame = egui::Frame::window(&ctx.global_style());
        let window_size = body + window_frame.total_margin().sum();
        let kin_nav = self.kin_nav(post.id);
        let recoil = if view == ViewerView::Image {
            self.viewer_recoil_scale(ctx)
        } else {
            1.0
        };
        // `fixed_size` names the outer frame. Add its complete footprint so the
        // body owns exactly `body`; egui persists that outer size by Id, hence
        // it must still be reasserted for every image.
        let window = egui::Window::new(VIEWER_ID)
            .id(egui::Id::new(VIEWER_ID))
            .title_bar(false)
            // Placed outright: an anchor centers by the size of the frame
            // before, and the loupe resizes the window as it scales.
            .fixed_pos(screen.center() - window_size * 0.5)
            .frame(window_frame)
            .fixed_size(window_size)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                let save = self.edict_status(Edict::SaveViewerImage);
                let copy = self.edict_status(Edict::CopyViewerImage);
                for action in viewer_title_bar(
                    ui,
                    &mut self.water,
                    &post,
                    self.local_favorites.contains(post.id),
                    self.viewer_tags_open,
                    view,
                    kin_nav,
                    save,
                    copy,
                    (view == ViewerView::Image).then(|| easel.scale(self.viewer_loupe)),
                ) {
                    match action {
                        ViewerAction::Copy => self.copy_full(ctx, post.id),
                        ViewerAction::Save => self.save_full(&post),
                        ViewerAction::Favorite => self.toggle_viewer_favorite(post.id),
                        ViewerAction::Tree => {
                            let _opened = self.open_family_tree();
                        }
                        ViewerAction::Tags => self.toggle_viewer_tags(ctx),
                        ViewerAction::Kin(step) => self.navigate_kin(step),
                        ViewerAction::Close => close = true,
                    }
                }
                match view {
                    ViewerView::Image => {
                        let _row = ui.allocate_ui_with_layout(
                            egui::vec2(body.x, image_box.y),
                            egui::Layout::left_to_right(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = gutter;
                                crate::witness_anchor!(
                                    ui,
                                    abv_contract::Target::ViewerSurface,
                                    egui::Rect::from_min_size(ui.cursor().left_top(), image_box)
                                );
                                if let Some(texture) = self.full.get(&post.id) {
                                    let texture_id = texture.id();
                                    let alpha = self.full_alpha(ctx, post.id);
                                    let (rect, response) = ui.allocate_exact_size(
                                        image_box,
                                        egui::Sense::CLICK | egui::Sense::DRAG,
                                    );
                                    let loupe = self.viewer_loupe;
                                    // A magnified image pans under the hand;
                                    // only the fit sits in the kin gate.
                                    let (drag, drag_step) = if loupe.is_some() {
                                        self.viewer_drag = KinDrag::default();
                                        (egui::Vec2::ZERO, None)
                                    } else {
                                        self.drag_kin(ctx, &response, kin_nav)
                                    };
                                    let image = easel.image(rect, loupe, ctx.pixels_per_point());
                                    let image = egui::Rect::from_center_size(
                                        rect.center() + (image.center() - rect.center()) * recoil,
                                        image.size() * recoil,
                                    )
                                    .translate(drag);
                                    let tint = egui::Color32::from_white_alpha(
                                        (alpha * 255.0).round() as u8,
                                    );
                                    let painter = ui.painter().with_clip_rect(rect);
                                    let cutting = if let Some((loupe, blade)) =
                                        loupe.zip(self.full_rgba.get(&post.id))
                                    {
                                        self.viewer_shards.paint(
                                            &painter,
                                            blade,
                                            texture_id,
                                            image,
                                            loupe.scale(),
                                            tint,
                                        )
                                    } else {
                                        let uv = egui::Rect::from_min_max(
                                            egui::Pos2::ZERO,
                                            egui::pos2(1.0, 1.0),
                                        );
                                        let _image = painter.image(texture_id, image, uv, tint);
                                        false
                                    };
                                    if cutting {
                                        ctx.request_repaint();
                                    }
                                    #[cfg(feature = "egui-test")]
                                    {
                                        self.viewer_painted = alpha >= 1.0
                                            && recoil >= 1.0
                                            && drag == egui::Vec2::ZERO
                                            && !response.dragged()
                                            && !cutting
                                            && ui.opacity() >= 1.0
                                            && !ui.is_sizing_pass();
                                    }
                                    self.water.pond_surface(response.rect);
                                    crate::witness_anchor!(
                                        ui,
                                        abv_contract::Target::ViewerImage,
                                        response.interact_rect
                                    );
                                    if response.clicked_by(egui::PointerButton::Primary)
                                        && let Some(pos) = response.interact_pointer_pos()
                                    {
                                        self.water.touch(pos);
                                    }
                                    if !inputs_blocked
                                        && response.secondary_clicked()
                                        && !self.open_family_tree()
                                    {
                                        self.rebuff_family_pullback(ctx, response.rect);
                                    }
                                    if !inputs_blocked {
                                        self.steer_loupe(ctx, &response, &easel);
                                    }
                                    if let Some(step) = drag_step {
                                        self.navigate_kin(step);
                                    }
                                } else if self.full_faults.contains(&post.id) {
                                    centered_box(ui, image_box, "full image failed");
                                } else if let Some(wait) = self.full_wait.get(&post.id).copied() {
                                    wait_box(ui, image_box, wait.opacity());
                                } else {
                                    wait_box(ui, image_box, 0.0);
                                }
                                if tags {
                                    self.viewer_tag_drawer(ui, &post, image_box.y);
                                }
                            },
                        );
                    }
                    ViewerView::Tree => {
                        if let Some(post) = self.family_tree_view(ui, image_box) {
                            self.focus_family_post(post);
                        }
                    }
                }
            });
        if let Some(window) = &window {
            self.viewer_rect = Some(window.response.rect);
        }
        let clicked_outside = !inputs_blocked
            && window
                .as_ref()
                .is_some_and(|window| outside_click(ctx, window.response.rect));
        close |= !inputs_blocked
            && input_view == ViewerView::Image
            && !self.tag_menu.is_open()
            && ctx
                .input(|input| exact_key_pressed(input, egui::Modifiers::NONE, egui::Key::Escape));
        if close || (self.viewer_gate == ViewerGate::Armed && clicked_outside) {
            self.gallery_center = self.foothold();
            self.viewer_post = None;
            self.viewer_gallery_anchor = None;
            self.viewer_result_seam = None;
            self.viewer_restore = None;
            self.viewer_gate = ViewerGate::Fresh;
            self.full.clear();
            self.full_rgba.clear();
            self.full_loaded_at.clear();
            self.full_wait.clear();
            self.full_faults.clear();
            self.full_residency.clear();
            self.full_recent.clear();
            self.viewer_tag_groups = None;
            self.viewer_family = None;
            self.viewer_view = ViewerView::Image;
            self.viewer_drag = KinDrag::default();
            self.set_loupe(None);
            self.viewer_recoil = None;
            self.viewer_tree_zoom = TREE_ZOOM_DEFAULT;
            self.viewer_tree_pan = egui::Vec2::ZERO;
            self.viewer_tree_fresh = true;
            self.water.close_pond();
            self.release_parked_hit();
            self.inscribe_session_state();
            ctx.request_repaint();
        } else {
            // A newly materialized fixed-size egui window settles its size and
            // centered position on successive passes. Drive both passes now;
            // otherwise its final placement waits for the user's next input.
            let settling = self.viewer_gate != ViewerGate::Armed;
            self.viewer_gate = match self.viewer_gate {
                ViewerGate::Fresh => ViewerGate::Settling,
                ViewerGate::Settling | ViewerGate::Armed => ViewerGate::Armed,
            };
            if settling {
                ctx.request_repaint();
            }
        }
    }

    fn full_alpha(&self, ctx: &egui::Context, id: PostId) -> f32 {
        let Some(born) = self.full_loaded_at.get(&id) else {
            return 1.0;
        };
        let t = (born.elapsed().as_secs_f32() / FULL_FADE.as_secs_f32()).clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        smooth(t)
    }

    fn family_tree_view(&mut self, ui: &mut egui::Ui, size: egui::Vec2) -> Option<PostRecord> {
        let Some(tree) = self.viewer_family.clone() else {
            centered_box(ui, size, "loading family");
            return None;
        };
        let (pond, camera) = ui.allocate_exact_size(size, egui::Sense::DRAG);
        let _background = ui.painter().rect_filled(pond, 0.0, chrome::PAGE);
        self.family_water.begin(crate::water::Domain::basin(pond));
        self.family_water
            .set_floor(Some(crate::water::Floor::deep(pond)));
        let wheel = if !self.guide.is_open()
            && !obscured(ui.ctx())
            && pond.contains(ui.ctx().pointer_latest_pos().unwrap_or_default())
        {
            take_wheel(ui.ctx())
        } else {
            0.0
        };
        let zoom = self.viewer_tree_zoom;
        let layout = TreeLayout::forge(&tree, zoom);
        let tile = TREE_TILE * zoom;
        if self.viewer_tree_fresh {
            if let Some(focus) = layout.centers.get(&tree.focus) {
                self.viewer_tree_pan = layout.size * 0.5 - *focus;
            }
            self.viewer_tree_fresh = false;
        }
        let origin = pond.center() - layout.size * 0.5 + self.viewer_tree_pan;
        let mut promoted = None;
        let mut drag = camera.drag_delta();
        let old_clip = ui.clip_rect();
        ui.set_clip_rect(pond);
        for node in tree.nodes.values() {
            let Some(&child_center) = layout.centers.get(&node.id) else {
                continue;
            };
            let Some(parent) = node.parent else {
                continue;
            };
            let Some(&parent_center) = layout.centers.get(&parent) else {
                continue;
            };
            let from = origin + parent_center + egui::vec2(0.0, tile * 0.5);
            let to = origin + child_center - egui::vec2(0.0, tile * 0.5);
            let elbow = f32::midpoint(from.y, to.y);
            for segment in [
                [from, egui::pos2(from.x, elbow)],
                [egui::pos2(from.x, elbow), egui::pos2(to.x, elbow)],
                [egui::pos2(to.x, elbow), to],
            ] {
                let _line = ui
                    .painter()
                    .line_segment(segment, egui::Stroke::new(1.0_f32, chrome::EDGE_STRONG));
            }
        }
        for node in tree.nodes.values() {
            let Some(&center) = layout.centers.get(&node.id) else {
                continue;
            };
            let rect = egui::Rect::from_center_size(origin + center, egui::Vec2::splat(tile));
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let response = ui.interact(
                rect,
                ui.make_persistent_id(("family-tile", node.id)),
                egui::Sense::CLICK | egui::Sense::DRAG,
            );
            if response.dragged() {
                drag = response.drag_delta();
            }
            crate::witness_anchor!(ui, abv_contract::Target::FamilyNode(node.id.0), rect);
            let plate = Plate::flat(rect);
            plate.paint(ui, response.hovered());
            if let Some(post) = &node.post {
                match self.thumbs.request(post, tile, true) {
                    Some(ThumbLoad::Ready(texture)) => plate.paint_image(ui, post, &texture),
                    Some(ThumbLoad::Loading) => paint_tile_text(ui, plate.rect, "loading"),
                    Some(ThumbLoad::Fault) => paint_tile_text(ui, plate.rect, "fault"),
                    None => paint_tile_text(ui, plate.rect, "no image"),
                }
                if self.local_favorites.contains(post.id) {
                    paint_favorite_badge(ui, plate.rect);
                }
                if response.hovered() {
                    self.family_water.hover(("family", post.id), plate.rect);
                }
                if response.clicked() {
                    self.family_water.click(plate.rect);
                    promoted = Some(post.clone());
                }
            } else {
                paint_tile_text(ui, plate.rect, &format!("#{}\nunavailable", node.id));
            }
            if node.id == tree.focus {
                let _focus = ui.painter().rect_stroke(
                    plate.rect.shrink(1.0),
                    egui::CornerRadius::same(TILE_RADIUS),
                    egui::Stroke::new(2.0_f32, chrome::HOT),
                    egui::StrokeKind::Inside,
                );
            }
        }
        ui.set_clip_rect(old_clip);
        if drag != egui::Vec2::ZERO {
            self.viewer_tree_pan += drag;
            self.viewer_tree_fresh = false;
            ui.ctx().request_repaint();
        }
        if promoted.is_none() && wheel != 0.0 {
            let next = (zoom * (wheel * TREE_ZOOM_RATE).exp()).clamp(TREE_ZOOM_MIN, TREE_ZOOM_MAX);
            if (next - zoom).abs() > f32::EPSILON {
                let pivot = ui
                    .ctx()
                    .pointer_latest_pos()
                    .unwrap_or_else(|| pond.center());
                let arm = pivot - pond.center();
                let dilation = next / zoom;
                self.viewer_tree_pan = arm - (arm - self.viewer_tree_pan) * dilation;
                self.viewer_tree_zoom = next;
                ui.ctx().request_repaint();
            }
        }
        promoted
    }

    pub(super) fn save_full(&mut self, post: &PostRecord) {
        let Some(url) = post.original_url().map(ToOwned::to_owned) else {
            self.status = format!("#{id} has no original media URL", id = post.id);
            return;
        };
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(save_filename(post, &url))
            .save_file()
        else {
            return;
        };
        if let Err(err) = self.worker.send(Command::SaveMedia {
            id: post.id,
            url: Some(url),
            path,
        }) {
            self.status = format!("{err:#}");
        } else {
            self.status = format!("saving #{id}", id = post.id);
        }
    }

    pub(super) fn copy_full(&mut self, ctx: &egui::Context, id: PostId) {
        let Some(blade) = self.full_rgba.get(&id) else {
            "full image is not loaded yet".clone_into(&mut self.status);
            return;
        };
        match RgbaImage::new(blade.size[0], blade.size[1], blade.rgba.clone()) {
            Ok(image) => {
                self.status = format!("copying #{id}…");
                self.copy = Some((id, Seizure::image(image, NativeWake::from_context(ctx))));
            }
            Err(error) => self.status = format!("copy #{id} failed: {error:#}"),
        }
    }

    /// Report the copy once the clipboard holds its image or refuses it.
    pub(super) fn settle_copy(&mut self) {
        let Some((id, seizure)) = self.copy.take() else {
            return;
        };
        match seizure.try_settle() {
            Ok(Ok(())) => self.status = format!("copied #{id}"),
            Ok(Err(error)) => self.status = format!("copy #{id} failed: {error:#}"),
            Err(pending) => self.copy = Some((id, pending)),
        }
    }

    pub(super) fn toggle_viewer_tags(&mut self, ctx: &egui::Context) {
        self.viewer_tags_open = !self.viewer_tags_open;
        self.inscribe_session_state();
        ctx.request_repaint();
    }
}

impl FullWait {
    fn opacity(self) -> f32 {
        let Self::NetworkFetch { born } = self else {
            return 0.0;
        };
        let age = born.elapsed();
        if age <= NETWORK_TEXT_DWELL {
            return 0.0;
        }
        let t = (age.saturating_sub(NETWORK_TEXT_DWELL).as_secs_f32() / FULL_FADE.as_secs_f32())
            .clamp(0.0, 1.0);
        smooth(t)
    }
}

fn viewer_texture_bound(ctx: &egui::Context) -> [u32; 2] {
    let screen = ctx.content_rect().size();
    let points = egui::vec2(
        (screen.x - VIEWER_FIT_MARGIN * 2.0).max(64.0),
        (screen.y - VIEWER_FIT_MARGIN * 2.0 - VIEWER_CHROME).max(64.0),
    );
    let pixels = points * ctx.pixels_per_point();
    [
        pixels.x.ceil().max(1.0) as u32,
        pixels.y.ceil().max(1.0) as u32,
    ]
}

fn save_filename(post: &PostRecord, url: &str) -> String {
    format!("danbooru-{}.{}", post.id, extension(url))
}

fn centered_box(ui: &mut egui::Ui, size: egui::Vec2, text: &str) {
    let _box = ui.allocate_ui_with_layout(
        size,
        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            let _label = ui.label(text);
        },
    );
}

fn wait_box(ui: &mut egui::Ui, size: egui::Vec2, opacity: f32) {
    let _box = ui.allocate_ui_with_layout(
        size,
        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            let alpha = (opacity * 255.0).round() as u8;
            if alpha > 0 {
                let text = egui::RichText::new("loading image")
                    .color(egui::Color32::from_white_alpha(alpha));
                let _label = ui.label(text);
                ui.ctx().request_repaint_after(Duration::from_millis(16));
            }
        },
    );
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn gallery_slot(posts: &[PostRecord], current: PostId, anchor: Option<PostId>) -> Option<usize> {
    posts
        .iter()
        .position(|post| post.id == current)
        .or_else(|| anchor.and_then(|id| posts.iter().position(|post| post.id == id)))
}

fn level_posts(tree: &FamilyTree, focus: PostId) -> Vec<PostRecord> {
    let Some(depth) = kin_depth(tree, focus) else {
        return Vec::new();
    };
    let mut posts = Vec::new();
    let mut seen = HashSet::new();
    collect_level(tree, tree.root, 0, depth, &mut seen, &mut posts);
    posts
}

fn collect_level(
    tree: &FamilyTree,
    id: PostId,
    depth: usize,
    target: usize,
    seen: &mut HashSet<PostId>,
    posts: &mut Vec<PostRecord>,
) {
    if !seen.insert(id) {
        return;
    }
    if depth == target {
        if let Some(post) = tree.post(id) {
            posts.push(post.clone());
        }
        return;
    }
    if let Some(node) = tree.node(id) {
        for child in &node.children {
            collect_level(tree, *child, depth + 1, target, seen, posts);
        }
    }
}

fn kin_depth(tree: &FamilyTree, mut id: PostId) -> Option<usize> {
    let mut seen = HashSet::new();
    for depth in 0..=tree.nodes.len() {
        if !seen.insert(id) {
            return None;
        }
        let node = tree.node(id)?;
        let Some(parent) = node.parent else {
            return (id == tree.root).then_some(depth);
        };
        id = parent;
    }
    None
}

/// Direct topology shared by title buttons, key presses, gestures, and the
/// tree cursor. Down means the first available child everywhere.
fn direct_kin_target(tree: &FamilyTree, id: PostId, step: KinStep) -> Option<PostRecord> {
    let node = tree.node(id)?;
    match step {
        KinStep::Parent => node.parent.and_then(|parent| tree.post(parent)).cloned(),
        KinStep::Children => node
            .children
            .iter()
            .find_map(|child| tree.post(*child))
            .cloned(),
        KinStep::Previous | KinStep::Next => {
            let peers = level_posts(tree, id);
            let slot = peers.iter().position(|peer| peer.id == id)?;
            (peers.len() > 1).then(|| match step {
                KinStep::Previous => peers[(slot + peers.len() - 1) % peers.len()].clone(),
                KinStep::Next => peers[(slot + 1) % peers.len()].clone(),
                KinStep::Parent | KinStep::Children => unreachable!(),
            })
        }
    }
}

fn drag_step(delta: egui::Vec2) -> Option<KinStep> {
    (delta.length_sq() > 1.0).then(|| {
        if delta.x.abs() >= delta.y.abs() {
            if delta.x > 0.0 {
                KinStep::Previous
            } else {
                KinStep::Next
            }
        } else if delta.y > 0.0 {
            KinStep::Parent
        } else {
            KinStep::Children
        }
    })
}

fn cardinal_extent(delta: egui::Vec2, step: KinStep) -> f32 {
    match step {
        KinStep::Previous => delta.x,
        KinStep::Parent => delta.y,
        KinStep::Children => -delta.y,
        KinStep::Next => -delta.x,
    }
    .max(0.0)
}

fn rubber_vec(delta: egui::Vec2, ceiling: f32) -> egui::Vec2 {
    let length = delta.length();
    if length <= f32::EPSILON {
        return egui::Vec2::ZERO;
    }
    delta * (ceiling * (length / ceiling).tanh() / length)
}

fn spring_recoil(t: f32) -> f32 {
    let root = (1.0 - KIN_SPRING_ZETA * KIN_SPRING_ZETA).sqrt();
    let phase = KIN_SPRING_OMEGA * root * t;
    (-KIN_SPRING_ZETA * KIN_SPRING_OMEGA * t).exp()
        * (phase.cos() + KIN_SPRING_ZETA / root * phase.sin())
}

struct TreeLayout {
    centers: BTreeMap<PostId, egui::Vec2>,
    size: egui::Vec2,
}

impl TreeLayout {
    fn forge(tree: &FamilyTree, zoom: f32) -> Self {
        let tile = TREE_TILE * zoom;
        let gap_x = TREE_GAP_X * zoom;
        let gap_y = TREE_GAP_Y * zoom;
        let mut centers = BTreeMap::new();
        let mut visited = HashSet::new();
        let mut leaf = 0_u32;
        let mut depth = 0_usize;
        let _root_x = place_branch(
            tree,
            tree.root,
            0,
            &mut leaf,
            &mut depth,
            &mut visited,
            &mut centers,
            tile,
            gap_x,
            gap_y,
        );
        let size = egui::vec2(
            (leaf.max(1) as f32 * (tile + gap_x) - gap_x).max(tile),
            (depth + 1) as f32 * tile + depth as f32 * gap_y,
        );
        Self { centers, size }
    }
}

fn place_branch(
    tree: &FamilyTree,
    id: PostId,
    level: usize,
    leaf: &mut u32,
    depth: &mut usize,
    visited: &mut HashSet<PostId>,
    centers: &mut BTreeMap<PostId, egui::Vec2>,
    tile: f32,
    gap_x: f32,
    gap_y: f32,
) -> f32 {
    *depth = (*depth).max(level);
    if !visited.insert(id) {
        return centers.get(&id).map_or(0.0, |center| center.x);
    }
    let children = tree
        .node(id)
        .map(|node| node.children.as_slice())
        .unwrap_or_default();
    let x = if children.is_empty() {
        let x = *leaf as f32 * (tile + gap_x) + tile * 0.5;
        *leaf += 1;
        x
    } else {
        let mut span = children.iter().map(|child| {
            place_branch(
                tree,
                *child,
                level + 1,
                leaf,
                depth,
                visited,
                centers,
                tile,
                gap_x,
                gap_y,
            )
        });
        let first = span.next().unwrap_or(0.0);
        let last = span.last().unwrap_or(first);
        f32::midpoint(first, last)
    };
    let y = level as f32 * (tile + gap_y) + tile * 0.5;
    let _old = centers.insert(id, egui::vec2(x, y));
    x
}

/// Claim an unmodified wheel gesture before the nested scroll area can turn
/// semantic tree zoom into accidental panning.
fn take_wheel(ctx: &egui::Context) -> f32 {
    let (raw, smooth) = ctx.input(|input| {
        let raw = input
            .events
            .iter()
            .filter_map(|event| match event {
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } if !modifiers.ctrl && !modifiers.command && !modifiers.alt => Some(match unit {
                    egui::MouseWheelUnit::Point => delta.y,
                    egui::MouseWheelUnit::Line => delta.y * 24.0,
                    egui::MouseWheelUnit::Page => delta.y * 240.0,
                }),
                _ => None,
            })
            .sum::<f32>();
        (raw, input.smooth_scroll_delta.y)
    });
    if raw == 0.0 && smooth == 0.0 {
        return 0.0;
    }
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            !matches!(
                event,
                egui::Event::MouseWheel { modifiers, .. }
                    if !modifiers.ctrl && !modifiers.command && !modifiers.alt
            )
        });
        input.smooth_scroll_delta.y = 0.0;
    });
    if raw == 0.0 { smooth } else { raw }
}

fn outside_click(ctx: &egui::Context, rect: egui::Rect) -> bool {
    ctx.input(|input| {
        input.pointer.any_click()
            && input
                .pointer
                .interact_pos()
                .is_some_and(|pos| !rect.contains(pos))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(id: u32) -> PostRecord {
        PostRecord {
            id: PostId(id),
            rating: crate::model::Rating::General,
            score: 0,
            favs: 0,
            width: 1,
            height: 1,
            created_at: String::new(),
            tags: Vec::new(),
            tag_hints: Vec::new(),
            preview_url: None,
            thumb_360_url: None,
            thumb_720_url: None,
            large_url: None,
            file_url: None,
        }
    }

    #[test]
    fn viewer_navigation_resolves_family_and_gallery_targets() {
        let root = PostId(1);
        let left = PostId(2);
        let right = PostId(3);
        let tree = FamilyTree {
            root,
            focus: root,
            nodes: BTreeMap::from([
                (
                    root,
                    crate::model::FamilyNode {
                        id: root,
                        parent: None,
                        children: vec![left, right],
                        post: Some(post(root.0)),
                        incomplete: false,
                    },
                ),
                (
                    left,
                    crate::model::FamilyNode {
                        id: left,
                        parent: Some(root),
                        children: Vec::new(),
                        post: Some(post(left.0)),
                        incomplete: false,
                    },
                ),
                (
                    right,
                    crate::model::FamilyNode {
                        id: right,
                        parent: Some(root),
                        children: Vec::new(),
                        post: Some(post(right.0)),
                        incomplete: false,
                    },
                ),
            ]),
        };
        assert_eq!(
            direct_kin_target(&tree, root, KinStep::Children).map(|post| post.id),
            Some(left)
        );

        let posts = [post(20), post(30), post(40)];
        assert_eq!(gallery_slot(&posts, PostId(10), Some(PostId(30))), Some(1));
        assert_eq!(gallery_slot(&posts, PostId(40), Some(PostId(30))), Some(2));
        let seam = ResultSeam::capture(&posts, PostId(30), 1);
        assert_eq!(seam.ray(ResultDirection::Left)[0], Some(PostId(20)));
        assert_eq!(seam.ray(ResultDirection::Right)[0], Some(PostId(40)));
    }

    #[test]
    fn result_wake_predicts_the_median_of_its_last_five_arrows() {
        let mut wake = ResultWake::default();
        assert_eq!(wake.bearing(), ResultDirection::Right);
        for direction in [
            ResultDirection::Left,
            ResultDirection::Left,
            ResultDirection::Left,
            ResultDirection::Right,
            ResultDirection::Right,
        ] {
            wake.record(direction);
        }
        assert_eq!(wake.bearing(), ResultDirection::Left);
        wake.record(ResultDirection::Right);
        assert_eq!(wake.bearing(), ResultDirection::Right);
    }
}
