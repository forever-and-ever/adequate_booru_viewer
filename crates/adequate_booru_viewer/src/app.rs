use anyhow::Result;
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::{Duration, Instant},
};

use crate::{
    application_paths::{ApplicationPaths, Claim, Strand, ViewerPaths as _},
    booru::TagDefinition,
    chrome,
    commands::{self, Edict},
    configuration::{
        Configuration, DanbooruConfig, FilterLibrary, FilterName, FilterSelection, MirrorConfig,
        MirrorPolicy, QueryConfig, SavedFilter, SessionState, ViewerSession, ViewerView, WaterMode,
        migrate_legacy_configuration,
    },
    controls,
    date::{CreatedDay, DateRange},
    favorites::LocalFavorites,
    filter_bank::{self, Bank},
    index::{CacheStats, Index, TagSuggestion, Tenure},
    media::{MediaCache, RgbaBlade, extension},
    model::{
        BoolOp, Corpus, FamilyBadge, FamilyTree, GalleryTopology, GroupCycle, PostId, PostRecord,
        Query, QueryAtom, QueryTextError, SearchHit, SearchTail, Sort, Tag, TagKind, TagPattern,
        TagPatternMatch, TagPolarity,
    },
    query_ui::{QueryAction, pattern_hover, render_query_tree},
    saved_filter_ui::{self, Action as SavedFilterAction, EntryEdit, NameEdit, ShelfEdit},
    tag_chroma,
    tag_menu::{
        HEIGHT as TAG_MENU_HEIGHT, TagGroups, TagMenu, WIDTH as TAG_MENU_WIDTH,
        position as tag_menu_pos,
    },
    tag_palette,
    trace::startup,
    trail::{CairnId, Trail},
    water::{Cut, Veil},
    worker::{AccountReadiness, BladeEpoch, Command, Event, Worker},
};

mod bench;
mod completion;
mod loading;
mod loupe;
mod palette;
mod panels;
mod refresh;
mod scroll;
mod trail;
mod viewer;
mod water;

use loupe::{Loupe, Shards};
use refresh::{AsyncPulse, PulseGate};
use scroll::ThumbCruise;
use viewer::{FullWait, ViewerGate};

use completion::TagCompletion;

use eternalist_apps::{
    ApplicationHeader, NativeWake, ScribeOutcome, SettledScribe,
    clipboard::{RgbaImage, Seizure},
    command_guide::CommandGuide,
    commands::{CommandDispatch, CommandStatus},
    configuration::ConfigurationLedger,
    panel_navigation::PanelNavigator,
    responsiveness::DrainBudget,
    settings::{SettingSpec, SettingsFile, SettingsSheet},
};

const INITIAL_RESULT_HORIZON: usize = 360;
const RESULT_HORIZON_GROWTH: usize = 2;
const MAX_RESTORED_RESULT_HORIZON: usize = 100_000;
const RESULT_TAIL_MARGIN: usize = 120;
const HIT_CACHE_LIMIT: usize = 24;
const EVENT_DRAIN: DrainBudget = DrainBudget::new(12, Duration::from_millis(3));
const AUTO_WARM_PAGES: u32 = 1;
const DANBOORU_SEARCH_PAGE_LIMIT: u32 = 1_000;
const MIN_IMAGES_PER_ROW: u16 = 1;
const MAX_IMAGES_PER_ROW: u16 = 12;
const MIN_TILE_EDGE: f32 = 72.0;
const GAP: f32 = 12.0;
const VIEWER_CHROME: f32 = 40.0;
const MAX_GROUP_DEPTH: usize = 8;
const PLATE_PAD: f32 = 4.0;
const TILE_RADIUS: u8 = 2;
const PREFETCH_DWELL: Duration = Duration::from_millis(120);
const VIEWER_PREFETCH_LOOKAHEAD: usize = 2;
const THUMB_PREFETCH_BUDGET: usize = 48;
const CONFIG_SETTLE: Duration = Duration::from_millis(400);
const VEIL_RADIUS: f32 = 2.0;
const TOOLTIP_VEIL_MARGIN: f32 = 2.0;
const VEIL_RISE: f32 = 0.12;
const VEIL_FALL: f32 = 0.06;
const ZOOM_DIM: f32 = 0.78;
const MENU_DIM: f32 = 0.62;
const TAG_DEFINITION_RETRY: Duration = Duration::from_secs(30);
const PREFETCH_SETTING: SettingSpec = SettingSpec::new(
    "prefetch_on_hover",
    "PREFETCH ON HOVER",
    "Fetch a reference image after the pointer dwells over its thumbnail.",
);
const MIRROR_SETTING: SettingSpec = SettingSpec::new(
    "background_mirror",
    "BACKGROUND MIRROR",
    "Keep the anonymous read-only Danbooru mirror current while ABV is open.",
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResultMotion {
    Previous,
    Next,
    PreviousRow,
    NextRow,
    First,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResultDirection {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default)]
struct ResultWake {
    samples: [Option<ResultDirection>; 5],
    cursor: usize,
}

#[derive(Clone, Copy, Debug)]
struct ResultSeam {
    origin: PostId,
    left: [Option<PostId>; VIEWER_PREFETCH_LOOKAHEAD],
    right: [Option<PostId>; VIEWER_PREFETCH_LOOKAHEAD],
}

fn exact_key_pressed(input: &egui::InputState, modifiers: egui::Modifiers, key: egui::Key) -> bool {
    input.events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key {
                key: candidate,
                pressed: true,
                modifiers: held,
                ..
            } if *candidate == key && held.matches_exact(modifiers)
        )
    })
}

impl ResultWake {
    fn record(&mut self, direction: ResultDirection) {
        self.samples[self.cursor] = Some(direction);
        self.cursor = (self.cursor + 1) % self.samples.len();
    }

    fn bearing(self) -> ResultDirection {
        let left = self
            .samples
            .into_iter()
            .filter(|sample| *sample == Some(ResultDirection::Left))
            .count();
        let right = self.samples.into_iter().flatten().count() - left;
        if left > right {
            ResultDirection::Left
        } else {
            ResultDirection::Right
        }
    }
}

impl ResultMotion {
    fn read(input: &egui::InputState) -> Option<Self> {
        [
            (egui::Key::ArrowLeft, Self::Previous),
            (egui::Key::ArrowRight, Self::Next),
            (egui::Key::PageUp, Self::PreviousRow),
            (egui::Key::PageDown, Self::NextRow),
            (egui::Key::Home, Self::First),
        ]
        .into_iter()
        .find_map(|(key, motion)| {
            exact_key_pressed(input, egui::Modifiers::NONE, key).then_some(motion)
        })
    }

    fn scroll_offset(self, current: f32, row_height: f32) -> Option<f32> {
        match self {
            Self::PreviousRow => Some((current - row_height).max(0.0)),
            Self::NextRow => Some(current + row_height),
            Self::First => Some(0.0),
            Self::Previous | Self::Next => None,
        }
    }

    const fn direction(self) -> Option<ResultDirection> {
        match self {
            Self::Previous => Some(ResultDirection::Left),
            Self::Next => Some(ResultDirection::Right),
            Self::PreviousRow | Self::NextRow | Self::First => None,
        }
    }
}

#[derive(Clone, Debug)]
enum TagDefinitionMemo {
    Pending(u64),
    Ready(Option<TagDefinition>),
    Fault { message: String, born: Instant },
}

#[derive(Clone, Debug)]
struct TagAddition {
    tag: Tag,
    kind: TagKind,
}

#[derive(Debug)]
enum TagPushNotice {
    Updated(usize),
    Fault(String),
}

#[derive(Debug, Default)]
struct TagPushDraft {
    target: Option<PostId>,
    entry: String,
    additions: Vec<TagAddition>,
    notice: Option<TagPushNotice>,
}

impl TagPushDraft {
    fn retarget(&mut self, target: PostId) {
        if self.target == Some(target) {
            return;
        }
        self.target = Some(target);
        self.entry.clear();
        self.additions.clear();
        self.notice = None;
    }

    fn acknowledge(&mut self) {
        let count = self.additions.len();
        self.entry.clear();
        self.additions.clear();
        self.notice = Some(TagPushNotice::Updated(count));
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent app-state flags (UI toggles + a one-shot pending), not a state machine"
)]
pub struct Bayonet {
    paths: ApplicationPaths,
    /// Legacy roots the claim left in place; the index status names them.
    strands: Vec<Strand>,
    index: Tenure,
    worker: Worker,
    query: Query,
    local_favorites: LocalFavorites,
    active_group: Vec<usize>,
    tag_entry: String,
    tag_entry_fault: Option<QueryTextError>,
    filter_name_entry: String,
    name_edit: NameEdit,
    filter_selection: FilterSelection,
    /// Every place the workbench has shown; here mirrors `filter_selection`
    /// and `query`.
    trail: Trail,
    filters: Bank,
    shelf_edit: Option<ShelfEdit>,
    entry_edit: Option<EntryEdit>,
    sort: Sort,
    gallery: GalleryTopology,
    date_range: DateRange,
    refresh_serial: u64,
    refresh_pulse: AsyncPulse,
    refresh_gate: PulseGate,
    stats_serial: u64,
    stats_pulse: AsyncPulse,
    stats_gate: PulseGate,
    hit: SearchHit,
    hit_key: HitKey,
    hit_cache: HitCache,
    /// Newest result snapshot held behind an interaction that must not reorder
    /// its live sequence.
    parked_hit: Option<(HitKey, SearchHit)>,
    /// The arrival whose first answer replaces the open viewer's sequence
    /// rather than parking behind it: the user asked for that sequence.
    reseat: Option<HitKey>,
    retrieval_horizon: usize,
    horizon_pending: bool,
    /// A user filter/sort change is in flight; the next `commit_hit` thwacks the
    /// pool with energy set by how many tiles the new result actually replaces.
    thwack_pending: bool,
    thumbs: HashMap<ThumbKey, TextureHandle>,
    thumb_inflight: HashSet<ThumbKey>,
    thumb_faults: HashSet<ThumbKey>,
    thumb_epoch: BladeEpoch,
    warm: WarmLedger,
    full: HashMap<PostId, TextureHandle>,
    full_rgba: HashMap<PostId, RgbaBlade>,
    /// The image copy whose clipboard seizure has not settled; a newer copy
    /// supersedes it.
    copy: Option<(PostId, Seizure)>,
    full_loaded_at: HashMap<PostId, Instant>,
    full_wait: HashMap<PostId, FullWait>,
    full_inflight: HashSet<PostId>,
    full_faults: HashSet<PostId>,
    /// Current image and speculative successors. Unlike `full_recent`, this
    /// set is rebuilt from the direction predictor every frame.
    full_residency: HashSet<PostId>,
    /// Five most recently viewed images, retained as decoded originals and
    /// prepared GPU textures until the viewer closes.
    full_recent: VecDeque<PostId>,
    result_wake: ResultWake,
    viewer_post: Option<PostRecord>,
    /// The global-result tile from which the current family excursion began.
    /// Family focus may leave `hit.posts`; this anchor must not.
    viewer_gallery_anchor: Option<PostId>,
    /// One departure through the result order that existed before favoriting
    /// moved the open image.
    viewer_result_seam: Option<ResultSeam>,
    viewer_gate: ViewerGate,
    viewer_rect: Option<egui::Rect>,
    family_serial: u64,
    viewer_family: Option<FamilyTree>,
    /// A tree-view restoration remains armed until its family projection lands.
    viewer_restore: Option<ViewerSession>,
    viewer_view: ViewerView,
    viewer_drag: viewer::KinDrag,
    /// The open image's magnification; none at fit.
    viewer_loupe: Option<Loupe>,
    viewer_shards: Shards,
    viewer_recoil: Option<Instant>,
    viewer_tree_zoom: f32,
    viewer_tree_pan: egui::Vec2,
    viewer_tree_fresh: bool,
    viewer_tags_open: bool,
    viewer_tag_groups: Option<(PostId, TagGroups)>,
    tag_definitions: HashMap<Tag, TagDefinitionMemo>,
    tag_definition_serial: u64,
    images_per_row: u16,
    /// Actual column count of one rendered result row; viewport constraints may
    /// narrow it below `images_per_row`.
    gallery_columns: usize,
    gallery_scroll_offset: f32,
    gallery_center: Option<PostId>,
    /// The first post of the gallery's middle visible row.
    gallery_focus: Option<PostId>,
    /// Inspector panel-fold state written to the session-state file. Seeded
    /// from that file and updated whenever a panel is folded or unfolded.
    panel_folds: BTreeMap<String, bool>,
    panels: PanelNavigator,
    guide: CommandGuide,
    settings: SettingsSheet,
    focus_tag_entry: bool,
    tag_menu: TagMenu,
    tag_menu_rect: Option<egui::Rect>,
    menu_cuts: Option<(egui::Rect, egui::Rect)>,
    water: crate::water::Surface,
    family_water: crate::water::Surface,
    water_mode: WaterMode,
    thumb_cruise: ThumbCruise,
    bench_open: bool,
    tag_kinds: HashMap<Tag, TagKind>,
    query_completion: TagCompletion,
    push_completion: TagCompletion,
    suggest_serial: u64,
    pattern_memo: HashMap<TagPattern, Vec<TagPatternMatch>>,
    pattern_demand: Vec<TagPattern>,
    pattern_serial: u64,
    refetch_inflight: HashSet<PostId>,
    danbooru_config: DanbooruConfig,
    danbooru_account: AccountReadiness,
    tag_push_draft: TagPushDraft,
    tag_push_inflight: Option<PostId>,
    font_scale: chrome::FontScale,
    prefetch_on_hover: bool,
    /// The configured policy; `valve` derives what the session runs.
    mirror_policy: MirrorPolicy,
    /// `--pause-mirror` holds the valve shut until the user sets a policy.
    launch_paused: bool,
    prefetched: HashSet<PostId>,
    hover_arm: Option<(PostId, Instant)>,
    empty_since: Option<Instant>,
    observed_filter_library: FilterLibrary,
    filter_library_scribe: SettledScribe<FilterLibrary>,
    configuration: ConfigurationLedger<Configuration>,
    session_state_scribe: SettledScribe<SessionState>,
    cache_status: String,
    warm_status: String,
    crawl_status: String,
    kin_status: String,
    status: String,
    living_wait: eternalist_apps::LivingWait,
    #[cfg(feature = "egui-test")]
    tiles: crate::witness::Tiles,
    #[cfg(feature = "egui-test")]
    viewer_painted: bool,
    #[cfg(feature = "egui-test")]
    search_answered: u64,
}

/// How one launch holds the mirror, chosen on the command line.
pub enum Launch {
    /// The configured mirror policy governs.
    Configured,
    /// `--pause-mirror`: the valve starts closed.
    Paused,
    /// `--sealed-index PATH`: browse that index read-only; nothing absorbs.
    Sealed(PathBuf),
}

/// The policy the session's valve runs.
fn valve(index: &Tenure, launch_paused: bool, policy: MirrorPolicy) -> MirrorPolicy {
    if index.sealed() || launch_paused {
        MirrorPolicy::Paused
    } else {
        policy
    }
}

fn valve_status(index: &Tenure, policy: MirrorPolicy, waking: &str) -> String {
    if index.sealed() {
        "sealed"
    } else if policy.active() {
        waking
    } else {
        "paused"
    }
    .to_owned()
}

impl Bayonet {
    #[cfg(feature = "egui-test")]
    pub fn witness_state(&self, text_edit_focused: bool) -> crate::witness::State {
        let water = match self.water_mode {
            WaterMode::Dry => "dry",
            WaterMode::Wet => "wet",
            WaterMode::ReallyWet => "really_wet",
        };
        let filter = match &self.filter_selection {
            FilterSelection::Scratch => "scratch".to_owned(),
            FilterSelection::Saved { name } => name.to_string(),
            FilterSelection::LocalFavorites => "local_favorites".to_owned(),
        };
        crate::witness::State {
            contract: abv_contract::UI_FINGERPRINT,
            water,
            filter,
            result_posts: self.hit.posts.len(),
            text_edit_focused,
            ui_panel_open: self
                .panel_folds
                .get("ui-controls")
                .copied()
                .unwrap_or(false),
            query_open: self
                .panel_folds
                .get("reference-query")
                .copied()
                .unwrap_or(true),
            active_group: self.active_group.clone(),
            images_per_row: self.images_per_row,
            guide_open: self.guide.is_open(),
            settings: crate::witness::Settings {
                open: self.settings.is_open(),
                fault: self.configuration.fault().map(ToString::to_string),
                settled: self.configuration.settled(),
            },
            prefetch_on_hover: self.prefetch_on_hover,
            mirror_active: self.valve().active(),
            viewer_tags_open: self.viewer_tags_open,
            tag_push_ready: self.danbooru_account.is_ready(),
            viewer: self
                .viewer_post
                .as_ref()
                .map(|post| crate::witness::Viewer {
                    post: post.id.0,
                    painted: self.viewer_painted,
                    loupe: self.viewer_loupe.map(Loupe::scale),
                }),
            search: crate::witness::Search {
                requested: self.refresh_serial,
                answered: self.search_answered,
            },
            tiles: self.tiles,
        }
    }

    pub fn open(ctx: &egui::Context, claim: Claim, launch: Launch) -> Result<Self> {
        startup("app.open.enter");
        let Claim { paths, strands } = claim;
        let configuration_path = paths.config_path();
        let filter_library_path = paths.filter_library_path();
        // The library file is the first-run marker. Its contents may lawfully
        // be empty after the user deletes the shipped seed.
        let first_run = !configuration_path.exists() && !filter_library_path.exists();
        let _migrated = migrate_legacy_configuration(&configuration_path, &filter_library_path)?;
        let filter_library_missing = !filter_library_path.exists();
        let configuration: ConfigurationLedger<Configuration> = ConfigurationLedger::raise(
            "abv-configuration-scribe",
            ctx,
            configuration_path,
            CONFIG_SETTLE,
        )?;
        let configuration_snapshot = configuration.live().clone();
        chrome::set_font_scale(ctx, configuration_snapshot.font_scale);
        let mut settings = SettingsSheet::default();
        if configuration.fault().is_some() {
            settings.require_attention(ctx);
        }
        let mirror_policy = configuration_snapshot.mirror.policy;
        let launch_paused = matches!(launch, Launch::Paused);
        startup("app.config.loaded");
        let local_favorites = LocalFavorites::load(paths.favorites_path())?;
        startup("app.favorites.loaded");
        let index = match launch {
            Launch::Sealed(path) => Tenure::Sealed(Index::seal(&path)?),
            Launch::Configured | Launch::Paused => {
                Tenure::Forged(Index::forge(&paths.index_path())?)
            }
        };
        startup("app.index.opened");
        let media = MediaCache::new(paths.media_dir())?;
        startup("app.media.opened");
        let account_config = configuration_snapshot.danbooru.account.clone();
        let valve = valve(&index, launch_paused, mirror_policy);
        let (worker, danbooru_account) = Worker::spawn(
            index.clone(),
            media,
            ctx.clone(),
            valve,
            account_config,
            paths.config.clone(),
        );
        startup("app.worker.spawned");
        let filter_library = FilterLibrary::load(&filter_library_path, first_run)?;
        let mut filters = filter_bank::forge(&filter_library);
        let mut session_state = SessionState::load(&paths.session_state_path());
        let viewer_session = session_state.viewer;
        let retrieval_horizon = viewer_session.map_or(INITIAL_RESULT_HORIZON, |viewer| {
            viewer
                .result_horizon
                .clamp(INITIAL_RESULT_HORIZON, MAX_RESTORED_RESULT_HORIZON)
        });
        if first_run {
            let _prior = session_state
                .panel_folds
                .insert("index-status".to_owned(), true);
        }
        for shelf in &mut filters.shelves {
            shelf.open = !session_state.closed_folders.contains(&shelf.name);
        }
        let mut filter_selection = match session_state.filter.clone() {
            FilterSelection::Saved { name } if filters.taken(&name) => {
                FilterSelection::Saved { name }
            }
            FilterSelection::LocalFavorites => FilterSelection::LocalFavorites,
            FilterSelection::Scratch | FilterSelection::Saved { .. } => FilterSelection::Scratch,
        };
        if first_run
            && filter_selection == FilterSelection::Scratch
            && let Some(name) = FilterName::forge(crate::configuration::SAFE_DEFAULT_FILTER)
            && filters.taken(&name)
        {
            filter_selection = FilterSelection::Saved { name };
        }
        let mut query = filter_selection
            .saved()
            .and_then(|active| filters.get(active))
            .map_or_else(
                || match filter_selection {
                    FilterSelection::Scratch => session_state.query.tree.clone(),
                    FilterSelection::LocalFavorites | FilterSelection::Saved { .. } => {
                        Query::default()
                    }
                },
                |filter| filter.query.clone(),
            );
        query.sort_atoms();
        let sort = session_state.sort;
        let date_range = clean_dates(session_state.dates);
        let scrubbed_dates = date_range != session_state.dates.normalized();
        let active_group = match filter_selection {
            FilterSelection::LocalFavorites => Vec::new(),
            FilterSelection::Scratch | FilterSelection::Saved { .. } => {
                query.clamp_group_path(&session_state.query.active_group)
            }
        };
        let mut trail = std::mem::take(&mut session_state.trail);
        trail.reconcile(|name| filters.taken(name));
        trail.revise(filter_selection.clone(), query.clone());
        let hit_key = HitKey::new(
            &query,
            filter_selection.corpus(),
            sort,
            date_range,
            session_state.gallery,
        );
        let session_state_path = paths.session_state_path();
        let session_state_scribe = SettledScribe::spawn(
            "abv-session-state-scribe",
            ctx,
            CONFIG_SETTLE,
            move |session_state: SessionState| session_state.save(&session_state_path),
        )?;
        let mut filter_library_scribe = SettledScribe::spawn(
            "abv-filter-library-scribe",
            ctx,
            CONFIG_SETTLE,
            move |library: FilterLibrary| library.save(&filter_library_path),
        )?;
        if filter_library_missing {
            filter_library_scribe.mark();
        }
        let mut app = Self {
            status: format!("index {}", index.path().display()),
            crawl_status: valve_status(&index, valve, "crawl waking"),
            kin_status: valve_status(&index, valve, "family index waking"),
            paths,
            strands,
            index,
            worker,
            query: query.clone(),
            local_favorites,
            active_group,
            tag_entry: String::new(),
            tag_entry_fault: None,
            filter_name_entry: String::new(),
            name_edit: NameEdit::Idle,
            filter_selection,
            trail,
            filters,
            shelf_edit: None,
            entry_edit: None,
            sort,
            gallery: session_state.gallery,
            date_range,
            refresh_serial: 0,
            refresh_pulse: AsyncPulse::Idle,
            refresh_gate: PulseGate::refresh(),
            stats_serial: 0,
            stats_pulse: AsyncPulse::Idle,
            stats_gate: PulseGate::stats(),
            hit: SearchHit::default(),
            hit_key,
            hit_cache: HitCache::default(),
            parked_hit: None,
            reseat: None,
            retrieval_horizon,
            horizon_pending: false,
            thwack_pending: false,
            thumbs: HashMap::new(),
            thumb_inflight: HashSet::new(),
            thumb_faults: HashSet::new(),
            thumb_epoch: BladeEpoch::ROOT,
            warm: WarmLedger::new(WarmKey::new(&query, sort)),
            full: HashMap::new(),
            full_rgba: HashMap::new(),
            copy: None,
            full_loaded_at: HashMap::new(),
            full_wait: HashMap::new(),
            full_inflight: HashSet::new(),
            full_faults: HashSet::new(),
            full_residency: HashSet::new(),
            full_recent: VecDeque::new(),
            result_wake: ResultWake::default(),
            viewer_post: None,
            viewer_gallery_anchor: None,
            viewer_result_seam: None,
            viewer_gate: ViewerGate::Fresh,
            viewer_rect: None,
            family_serial: 0,
            viewer_family: None,
            viewer_restore: None,
            viewer_view: ViewerView::Image,
            viewer_drag: viewer::KinDrag::default(),
            viewer_loupe: None,
            viewer_shards: Shards::default(),
            viewer_recoil: None,
            viewer_tree_zoom: viewer::TREE_ZOOM_DEFAULT,
            viewer_tree_pan: egui::Vec2::ZERO,
            viewer_tree_fresh: true,
            viewer_tags_open: session_state.viewer_tags_open,
            viewer_tag_groups: None,
            tag_definitions: HashMap::new(),
            tag_definition_serial: 0,
            images_per_row: session_state
                .images_per_row
                .clamp(MIN_IMAGES_PER_ROW, MAX_IMAGES_PER_ROW),
            gallery_columns: 1,
            gallery_scroll_offset: 0.0,
            gallery_center: None,
            gallery_focus: None,
            panel_folds: session_state.panel_folds,
            panels: PanelNavigator::default(),
            guide: CommandGuide::default(),
            settings,
            focus_tag_entry: false,
            tag_menu: TagMenu::Closed,
            tag_menu_rect: None,
            menu_cuts: None,
            water: crate::water::Surface::new(match session_state.water {
                WaterMode::Dry => crate::water::Wetness::Dry,
                WaterMode::Wet => crate::water::Wetness::Wet,
                WaterMode::ReallyWet => crate::water::Wetness::Deluge,
            }),
            family_water: crate::water::Surface::new(match session_state.water {
                WaterMode::Dry => crate::water::Wetness::Dry,
                WaterMode::Wet => crate::water::Wetness::Wet,
                WaterMode::ReallyWet => crate::water::Wetness::Deluge,
            }),
            water_mode: session_state.water,
            thumb_cruise: ThumbCruise::default(),
            bench_open: false,
            tag_kinds: HashMap::new(),
            query_completion: TagCompletion::default(),
            push_completion: TagCompletion::default(),
            suggest_serial: 0,
            pattern_memo: HashMap::new(),
            pattern_demand: Vec::new(),
            pattern_serial: 0,
            refetch_inflight: HashSet::new(),
            danbooru_config: configuration_snapshot.danbooru.clone(),
            danbooru_account,
            tag_push_draft: TagPushDraft::default(),
            tag_push_inflight: None,
            font_scale: configuration_snapshot.font_scale,
            prefetch_on_hover: configuration_snapshot.prefetch_on_hover,
            mirror_policy,
            launch_paused,
            prefetched: HashSet::new(),
            hover_arm: None,
            empty_since: None,
            observed_filter_library: filter_library,
            filter_library_scribe,
            configuration,
            session_state_scribe,
            cache_status: "cache measuring".to_owned(),
            warm_status: "query warm idle".to_owned(),
            living_wait: eternalist_apps::LivingWait::default(),
            #[cfg(feature = "egui-test")]
            tiles: crate::witness::Tiles::default(),
            #[cfg(feature = "egui-test")]
            viewer_painted: false,
            #[cfg(feature = "egui-test")]
            search_answered: 0,
        };
        startup("app.state.built");
        // Persist the first-run seed and its initial selection.
        if first_run {
            app.inscribe_durable_state();
        }
        if scrubbed_dates {
            app.inscribe_durable_state();
        }
        app.restore_viewer(viewer_session);
        app.strike(true, AUTO_WARM_PAGES);
        startup("app.initial.reap.done");
        Ok(app)
    }

    /// One full application frame: drain workers, settle gates, paint.
    pub fn pulse(&mut self, ui: &mut egui::Ui) {
        #[cfg(feature = "egui-test")]
        {
            self.tiles = crate::witness::Tiles::default();
            self.viewer_painted = false;
        }
        let ctx = ui.ctx().clone();
        chrome::set_font_scale(&ctx, self.configuration.live().font_scale);
        if self.configuration.absorb() && self.configuration.fault().is_none() {
            self.adopt_configuration(&ctx);
        }
        if self.configuration.fault().is_some() {
            self.settings.require_attention(&ctx);
        }
        let product_modal = self.tag_menu.is_open() || self.bench_open;
        let settings_was_open = self.settings.is_open();
        let settings_invoked =
            !product_modal && !self.guide.is_open() && self.settings.take_shortcut(&ctx);
        if !settings_was_open && self.settings.is_open() && self.configuration.settled() {
            let _requested = self.configuration.request_reload();
        }
        let guide_invoked = !product_modal
            && !settings_invoked
            && !self.settings.is_open()
            && self.guide.take_shortcuts(&ctx);
        if !settings_invoked
            && !self.settings.is_open()
            && !guide_invoked
            && !self.guide.is_open()
            && !self.tag_menu.is_open()
            && !self.bench_open
        {
            let context = if self.viewer_post.is_some() {
                commands::Context::Viewer
            } else {
                commands::Context::Workbench
            };
            let dispatch = if self.viewer_post.is_some() {
                commands::canon().route_in_modal(&ctx, viewer::layer(), &[context], |edict| {
                    self.edict_status(edict)
                })
            } else {
                commands::canon().route(&ctx, &[context], |edict| self.edict_status(edict))
            };
            if let Some(dispatch) = dispatch.or_else(|| self.thumb_dispatch(&ctx)) {
                self.apply_edict(&ctx, dispatch);
            }
        }
        self.zoom_tiles(&ctx);
        self.drain(&ctx);
        self.settle_copy();
        let _gates = self.flush_pulse_gates(Instant::now());
        self.absorb_persistence();
        self.paint(ui);
        self.bench(&ctx);
        self.command_guide(ui);
        self.show_settings(&ctx);
    }

    pub fn service_deadline(&self, _now: Instant) -> Option<Instant> {
        self.session_state_scribe
            .deadline()
            .into_iter()
            .chain(self.filter_library_scribe.deadline())
            .chain(self.configuration.deadline())
            .chain(self.pulse_gate_deadline())
            .min()
    }

    pub fn service_deadline_reached(&mut self, now: Instant) -> bool {
        let mut changed = self.configuration.service_deadline_reached(now);
        changed |= self.flush_pulse_gates(now);
        if self
            .session_state_scribe
            .deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            let session_state = self.session_state_projection();
            if let Err(error) = self.session_state_scribe.tend(now, || session_state) {
                self.status = format!("session-state scribe failed: {error:#}");
                changed = true;
            }
        }
        if self
            .filter_library_scribe
            .deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            let library = filter_bank::project(&self.filters);
            if let Err(error) = self.filter_library_scribe.tend(now, || library) {
                self.status = format!("filter-library scribe failed: {error:#}");
                changed = true;
            }
        }
        changed
    }

    fn edict_status(&self, edict: Edict) -> CommandStatus<'static> {
        match edict {
            Edict::NextQueryGroup
                if self
                    .query
                    .cycle_group_path(&self.active_group, GroupCycle::Forward)
                    == self.active_group =>
            {
                CommandStatus::Disabled("the query has only one group")
            }
            Edict::PreviousQueryGroup
                if self
                    .query
                    .cycle_group_path(&self.active_group, GroupCycle::Backward)
                    == self.active_group =>
            {
                CommandStatus::Disabled("the query has only one group")
            }
            Edict::ToggleViewerTags
                if self.viewer_post.is_some() && self.viewer_view == ViewerView::Tree =>
            {
                CommandStatus::Hidden
            }
            Edict::OpenViewerTree if self.viewer_view == ViewerView::Tree => CommandStatus::Hidden,
            Edict::OpenViewerTree
                if self
                    .viewer_family
                    .as_ref()
                    .and_then(FamilyTree::badge)
                    .is_none() =>
            {
                CommandStatus::Disabled("the family tree is not available yet")
            }
            Edict::SaveViewerImage
                if self
                    .viewer_post
                    .as_ref()
                    .and_then(PostRecord::original_url)
                    .is_none() =>
            {
                CommandStatus::Disabled("the original media is unavailable")
            }
            Edict::Back if self.trail.behind().is_none() => {
                CommandStatus::Disabled("nothing to go back to")
            }
            Edict::Forward if self.trail.ahead().next().is_none() => {
                CommandStatus::Disabled("nothing to go forward to")
            }
            Edict::FocusTagEntry
            | Edict::NextQueryGroup
            | Edict::PreviousQueryGroup
            | Edict::OpenViewerTree
            | Edict::ToggleViewerTags
            | Edict::ToggleViewerFavorite
            | Edict::SaveViewerImage
            | Edict::CopyViewerImage
            | Edict::Back
            | Edict::Forward => CommandStatus::Enabled,
        }
    }

    fn apply_edict(&mut self, ctx: &egui::Context, dispatch: CommandDispatch<'_, Edict>) {
        let edict = match dispatch {
            CommandDispatch::Invoke(edict) => edict,
            CommandDispatch::Refused { reason, .. } => {
                self.status = format!("unavailable: {reason}");
                return;
            }
        };
        match edict {
            Edict::FocusTagEntry => {
                let _prior = self.panel_folds.insert("reference-query".to_owned(), true);
                self.focus_tag_entry = true;
                self.inscribe_durable_state();
            }
            Edict::NextQueryGroup => self.cycle_query_group(GroupCycle::Forward),
            Edict::PreviousQueryGroup => self.cycle_query_group(GroupCycle::Backward),
            Edict::OpenViewerTree => {
                let _opened = self.open_family_tree();
            }
            Edict::ToggleViewerTags => self.toggle_viewer_tags(ctx),
            Edict::ToggleViewerFavorite => {
                if let Some(id) = self.viewer_post.as_ref().map(|post| post.id) {
                    self.toggle_viewer_favorite(id);
                }
            }
            Edict::SaveViewerImage => {
                if let Some(post) = self.viewer_post.clone() {
                    self.save_full(&post);
                }
            }
            Edict::CopyViewerImage => {
                if let Some(id) = self.viewer_post.as_ref().map(|post| post.id) {
                    self.copy_full(ctx, id);
                }
            }
            Edict::Back => {
                if let Some(to) = self.trail.behind() {
                    self.retrace(to);
                }
            }
            Edict::Forward => {
                let next = self.trail.ahead().next();
                if let Some(to) = next {
                    self.retrace(to);
                }
            }
        }
    }

    fn cycle_query_group(&mut self, cycle: GroupCycle) {
        let active = self.query.cycle_group_path(&self.active_group, cycle);
        if self.active_group != active {
            self.active_group = active;
            self.sync_active_filter();
            self.inscribe_durable_state();
        }
    }

    /// Optical veil for the boiler's water pass, in logical points. The active
    /// surface performs the sole logical-to-physical conversion.
    /// `None` while no veil is showing (the common case — zero GPU cost).
    ///
    /// While a veil is fading out its cutouts are dropped, so the blur turns
    /// uniform and recedes evenly instead of leaving sharp negative space.
    pub fn water_veil(&self, ctx: &egui::Context, tooltip_rects: &[egui::Rect]) -> Option<Veil> {
        let viewer_open = self.viewer_post.is_some();
        let viewer_strength = veil_strength(ctx, "water-viewer", viewer_open);
        if viewer_strength > 0.0 {
            let cuts = if viewer_open && let Some(rect) = self.viewer_rect {
                let cut = match self.viewer_view {
                    ViewerView::Image => Cut::barrier(rect, VEIL_RADIUS),
                    ViewerView::Tree => Cut::aperture(rect, VEIL_RADIUS),
                };
                // Tooltip plates remain shallow water obstacles, but belong to
                // the modal foreground and therefore escape its optical veil.
                let tooltip = tooltip_extent(tooltip_rects).map_or(Cut::NONE, |rect| {
                    Cut::aperture(rect.expand(TOOLTIP_VEIL_MARGIN), VEIL_RADIUS)
                });
                [cut, tooltip]
            } else {
                [Cut::NONE, Cut::NONE]
            };
            return Some(Veil {
                cuts,
                strength: viewer_strength,
                dim: ZOOM_DIM,
                blur: 1.0,
            });
        }
        let menu_open = self.tag_menu.is_open();
        let menu_strength = veil_strength(ctx, "water-menu", menu_open);
        if menu_strength > 0.0 {
            let cuts = if menu_open && let Some((tile, menu)) = self.menu_cuts {
                [Cut::barrier(tile, 0.0), Cut::barrier(menu, VEIL_RADIUS)]
            } else {
                [Cut::NONE, Cut::NONE]
            };
            // Pure dim: blur-glow from neighboring tiles fights the isolation.
            return Some(Veil {
                cuts,
                strength: menu_strength,
                dim: MENU_DIM,
                blur: 0.0,
            });
        }
        None
    }

    fn install_query(&mut self, query: Query) {
        self.install_query_at(query, self.active_group.clone());
    }

    fn install_dates(&mut self, dates: DateRange) {
        let dates = clean_dates(dates);
        if self.date_range == dates {
            return;
        }
        self.remember_hit();
        self.date_range = dates;
        self.reset_retrieval_horizon();
        // A `strike` is about to replace the tiles, so never blank to a loading
        // card in the meantime: restore a cached hit if we have one, else leave
        // the current tiles up and let the async result swap in. `commit_hit`
        // retains unchanged thumbnails by id, so the grid updates without a flash,
        // and thwacks the pool by how much actually changed (set before the
        // restore, so a cache-hit commit reads it too).
        self.thwack_pending = true;
        let _ = self.restore_hit();
        self.inscribe_durable_state();
        if dates.active() {
            "date range active; upstream warm suspended".clone_into(&mut self.warm_status);
        }
        self.strike(!dates.active(), AUTO_WARM_PAGES);
    }

    fn install_query_at(&mut self, query: Query, active_group: Vec<usize>) {
        let mut query = query;
        query.sort_atoms();
        self.reseat = None;
        if self.filter_selection == FilterSelection::LocalFavorites && !query.is_empty() {
            self.filter_selection = FilterSelection::Scratch;
        }
        self.remember_hit();
        self.active_group = query.clamp_group_path(&active_group);
        self.query = query;
        self.reset_retrieval_horizon();
        // Keep the current tiles up until the async `strike` swaps in the new
        // ones (or restore a cached hit) — no loading-card flash on a re-query;
        // `commit_hit` thwacks by how much actually changed.
        self.thwack_pending = true;
        let _ = self.restore_hit();
        let query = self.query.clone();
        self.align_warm(&query);
        self.inscribe_durable_state();
        self.strike(true, AUTO_WARM_PAGES);
    }

    fn remember_hit(&mut self) {
        self.hit_cache.put(self.hit_key.clone(), self.hit.clone());
    }

    fn restore_hit(&mut self) -> bool {
        // The key just changed, so any result deferred behind an open tag menu
        // was for the old key — drop it lest it commit stale when the menu closes.
        self.parked_hit = None;
        let key = self.live_hit_key();
        let Some(hit) = self.hit_cache.get(&key) else {
            return false;
        };
        self.retrieval_horizon = self.retrieval_horizon.max(hit.horizon);
        self.commit_hit(key, hit);
        true
    }

    fn install_hit(&mut self, hit: SearchHit) {
        let key = self.live_hit_key();
        let reseat = self.reseat.take_if(|arrival| *arrival == key).is_some();
        if !reseat && (self.tag_menu.is_open() || self.viewer_post.is_some()) {
            self.parked_hit = Some((key, hit));
            return;
        }
        self.commit_hit(key, hit);
    }

    fn commit_hit(&mut self, key: HitKey, hit: SearchHit) {
        // A user filter/sort change thwacks the pool by how much it actually
        // replaced — zero for the appends/tail-trims a date scroll makes, full
        // for a reorder or re-query. Read before `self.hit` is overwritten.
        if std::mem::take(&mut self.thwack_pending) {
            let energy = swap_fraction(&self.hit.posts, &hit.posts);
            if energy > 0.0 {
                self.water.thwack(self.water.domain(), energy);
            }
        }
        if posts_changed(&self.hit.posts, &hit.posts) {
            self.advance_thumb_epoch();
        }
        self.hit = hit;
        self.hit_key = key;
        let mut live = self
            .hit
            .posts
            .iter()
            .map(|post| post.id)
            .collect::<HashSet<_>>();
        if let Some(tree) = &self.viewer_family {
            live.extend(
                tree.nodes
                    .values()
                    .filter_map(|node| node.post.as_ref().map(|post| post.id)),
            );
        }
        self.thumbs.retain(|key, _| live.contains(&key.id));
        self.thumb_faults.retain(|key| live.contains(&key.id));
        self.prefetched.retain(|id| live.contains(id));
    }

    fn close_tag_menu(&mut self) {
        self.tag_menu = TagMenu::Closed;
        self.tag_menu_rect = None;
        self.release_parked_hit();
    }

    fn release_parked_hit(&mut self) {
        if self.tag_menu.is_open() || self.viewer_post.is_some() {
            return;
        }
        if let Some((key, hit)) = self.parked_hit.take() {
            self.commit_hit(key, hit);
        }
    }

    fn reset_retrieval_horizon(&mut self) {
        self.retrieval_horizon = INITIAL_RESULT_HORIZON;
        self.horizon_pending = false;
    }

    fn deepen_results(&mut self) {
        let key = HitKey::new(
            &self.query,
            self.filter_selection.corpus(),
            self.sort,
            self.date_range,
            self.gallery,
        );
        if self.horizon_pending
            || self.tag_menu.is_open()
            || self.hit_key != key
            || self.hit.tail != SearchTail::Open
        {
            return;
        }
        let base = self.retrieval_horizon.max(self.hit.horizon).max(1);
        let next = base.saturating_mul(RESULT_HORIZON_GROWTH);
        if next == base {
            return;
        }
        self.retrieval_horizon = next;
        self.horizon_pending = true;
        self.status = format!("search extending to {next} indexed matches");
        self.request_refresh();
    }

    fn advance_thumb_epoch(&mut self) {
        self.thumb_epoch = self.thumb_epoch.advance();
        self.thumb_inflight.clear();
        self.thumb_cruise = ThumbCruise::default();
        if let Err(err) = self.worker.send(Command::CullBlades {
            epoch: self.thumb_epoch,
        }) {
            self.status = format!("{err:#}");
        }
    }

    fn add_atom(&mut self, atom: QueryAtom, polarity: TagPolarity) {
        let mut query = self.query.clone();
        if query.push_atom(&self.active_group, atom, polarity) {
            self.install_query(query);
        }
    }

    fn remove_atom(&mut self, atom: &QueryAtom) {
        let mut query = self.query.clone();
        query.remove_atom(atom);
        self.install_query(query);
    }

    fn toggle_local_favorite(&mut self, id: PostId) {
        match self.local_favorites.toggle(id) {
            Ok(favorite) => {
                self.hit_cache.clear();
                self.parked_hit = None;
                if self.filter_selection == FilterSelection::LocalFavorites && !favorite {
                    self.hit.posts.retain(|post| post.id != id);
                }
                self.hit
                    .posts
                    .sort_by_key(|post| !self.local_favorites.contains(post.id));
                self.status = if favorite {
                    format!("favorited #{id}")
                } else {
                    format!("unfavorited #{id}")
                };
                self.request_refresh();
            }
            Err(err) => self.status = format!("{err:#}"),
        }
    }

    fn save_current_filter(&mut self) {
        if self.filter_selection == FilterSelection::LocalFavorites {
            "the built-in favorites filter is immutable".clone_into(&mut self.status);
            return;
        }
        let typed = FilterName::forge(&self.filter_name_entry);
        let name = typed.unwrap_or_else(|| {
            self.filter_selection
                .saved()
                .cloned()
                .unwrap_or_else(|| filter_bank::spare(&self.filters, &self.query))
        });
        self.upsert_filter(name.clone(), self.query.clone());
        self.filter_selection = FilterSelection::Saved { name: name.clone() };
        self.filter_name_entry.clear();
        self.name_edit = NameEdit::Idle;
        self.status = format!("saved filter `{name}`");
        self.inscribe_durable_state();
    }

    /// The key of the results the live query, corpus, sort, dates and topology
    /// ask for.
    fn live_hit_key(&self) -> HitKey {
        HitKey::new(
            &self.query,
            self.filter_selection.corpus(),
            self.sort,
            self.date_range,
            self.gallery,
        )
    }

    fn rename_filter(&mut self) {
        let Some(old) = self.filter_selection.saved().cloned() else {
            "no active filter to rename".clone_into(&mut self.status);
            return;
        };
        let Some(new) = FilterName::forge(&self.filter_name_entry) else {
            "rename needs a nonempty filter name".clone_into(&mut self.status);
            return;
        };
        if self.rename_filter_to(&old, new) {
            self.filter_name_entry.clear();
            self.name_edit = NameEdit::Idle;
        }
    }

    fn rename_filter_to(&mut self, old: &FilterName, new: FilterName) -> bool {
        if old == &new {
            return true;
        }
        if self.filters.taken(&new) {
            self.status = format!("filter `{new}` already exists");
            return false;
        }
        if !self.filters.rename(old, new.clone()) {
            return false;
        }
        self.trail.rename(old, &new);
        if self.filter_selection.saved() == Some(old) {
            self.upsert_filter(new.clone(), self.query.clone());
            self.filter_selection = FilterSelection::Saved { name: new.clone() };
        }
        self.status = format!("renamed filter `{old}` → `{new}`");
        self.inscribe_durable_state();
        true
    }

    fn begin_name_edit(&mut self) {
        if self.filter_selection == FilterSelection::LocalFavorites {
            "the built-in favorites filter cannot be renamed".clone_into(&mut self.status);
            return;
        }
        self.filter_name_entry = self
            .filter_selection
            .saved()
            .map(ToString::to_string)
            .unwrap_or_default();
        self.name_edit = NameEdit::Arming;
    }

    fn delete_filter(&mut self, name: &FilterName) {
        let Some(removed) = self.filters.remove(name) else {
            return;
        };
        self.trail.reconcile(|name| self.filters.taken(name));
        if self.filter_selection.saved() == Some(&removed.name) {
            self.filter_selection = FilterSelection::Scratch;
        }
        self.status = format!("deleted filter `{}`", removed.name);
        self.inscribe_durable_state();
    }

    fn sync_active_filter(&mut self) {
        let Some(name) = self.filter_selection.saved().cloned() else {
            return;
        };
        self.upsert_filter(name, self.query.clone());
    }

    fn upsert_filter(&mut self, name: FilterName, query: Query) {
        self.filters.upsert(SavedFilter::new(name, query));
    }

    fn align_warm(&mut self, query: &Query) {
        let key = WarmKey::new(query, self.sort);
        self.warm.activate(key);
    }

    fn dispatch_warm(&mut self, query: Query, pages: u32) -> Result<()> {
        if self.index.sealed() {
            "index sealed; upstream warm suspended".clone_into(&mut self.warm_status);
            return Ok(());
        }
        if self.filter_selection.corpus() == Corpus::LocalFavorites {
            "local favorites; upstream warm suspended".clone_into(&mut self.warm_status);
            return Ok(());
        }
        if self.date_range.active() {
            "date range active; upstream warm suspended".clone_into(&mut self.warm_status);
            return Ok(());
        }
        self.align_warm(&query);
        if pages == 0 {
            return Ok(());
        }
        let cursor = self.warm.active_mut();
        cursor.stride = cursor.stride.max(pages);
        if cursor.state != WarmState::Idle {
            return Ok(());
        }
        let first_page = cursor.next_page;
        if first_page > DANBOORU_SEARCH_PAGE_LIMIT {
            cursor.state = WarmState::Exhausted;
            self.warm_status = format!(
                "query warm hit Danbooru page cap after {} p{}",
                self.warm.active_key().label(),
                DANBOORU_SEARCH_PAGE_LIMIT
            );
            return Ok(());
        }
        let pages = cursor
            .stride
            .max(1)
            .min(DANBOORU_SEARCH_PAGE_LIMIT - first_page + 1);
        cursor.state = WarmState::InFlight;
        let last_page = first_page.saturating_add(pages.saturating_sub(1));
        self.warm_status = format!(
            "query warm {} p{}..p{}",
            self.warm.active_key().label(),
            first_page,
            last_page
        );
        let send = self.worker.send(Command::Warm {
            query,
            sort: self.sort,
            first_page,
            pages,
        });
        if let Err(err) = send {
            self.warm.active_mut().state = WarmState::Idle;
            "query warm fault".clone_into(&mut self.warm_status);
            return Err(err);
        }
        Ok(())
    }

    fn drain(&mut self, ctx: &egui::Context) {
        let mut drain = EVENT_DRAIN.arm();
        while let Some(event) = drain.take(|| self.worker.take_event()) {
            match event {
                Event::Refreshed { serial, hit } => {
                    self.finish_refresh(serial, Some(hit), ctx);
                }
                Event::RefreshFault { serial, fault } => {
                    if self.refresh_pulse.inflight_serial() == Some(serial) {
                        self.status = fault;
                    }
                    self.finish_refresh(serial, None, ctx);
                }
                Event::Stats { serial, stats } => {
                    self.finish_stats(serial, Some(stats), ctx);
                }
                Event::StatsFault { serial, fault } => {
                    if self.stats_pulse.inflight_serial() == Some(serial) {
                        self.cache_status = format!("cache stats fault: {fault}");
                    }
                    self.finish_stats(serial, None, ctx);
                }
                Event::Warmed {
                    query_key,
                    sort,
                    first_page,
                    pages,
                    posts,
                    exhausted,
                } => {
                    let event_key = WarmKey {
                        query: query_key,
                        sort,
                    };
                    let active = self.warm.active_key() == &event_key;
                    let cursor = self.warm.get_mut(event_key.clone());
                    cursor.state = if exhausted {
                        WarmState::Exhausted
                    } else {
                        WarmState::Idle
                    };
                    cursor.next_page = cursor.next_page.max(first_page.saturating_add(pages));
                    let cursor = *cursor;
                    if self.date_range.active() {
                        "date range active; upstream warm suspended"
                            .clone_into(&mut self.warm_status);
                    } else if active {
                        self.warm_status = if exhausted {
                            let last_page = first_page.saturating_add(pages.saturating_sub(1));
                            format!(
                                "query warm exhausted after {} p{}",
                                event_key.label(),
                                last_page
                            )
                        } else {
                            format!(
                                "query warm +{posts} {}; next p{}",
                                event_key.label(),
                                cursor.next_page
                            )
                        };
                    }
                    self.nudge_refresh();
                    self.nudge_stats();
                    if posts > 0 {
                        self.pattern_demand.clear();
                    }
                    if active && !self.date_range.active() && cursor.state != WarmState::Exhausted {
                        let query = self.query.clone();
                        if let Err(err) = self.dispatch_warm(query, cursor.stride) {
                            self.status = format!("{err:#}");
                        }
                    }
                    ctx.request_repaint();
                }
                Event::WarmFault {
                    query_key,
                    sort,
                    first_page,
                    fault,
                } => {
                    let key = WarmKey {
                        query: query_key,
                        sort,
                    };
                    self.warm.get_mut(key.clone()).state = WarmState::Idle;
                    if self.warm.active_key() == &key {
                        self.warm_status =
                            format!("query warm fault at {} p{first_page}", key.label());
                        self.status = fault;
                    }
                    ctx.request_repaint();
                }
                Event::Crawled { posts, before } => {
                    self.crawl_status = before.map_or_else(
                        || "crawl reached empty page".to_owned(),
                        |before| format!("crawl +{posts}; before #{before}"),
                    );
                    self.nudge_refresh();
                    self.nudge_stats();
                    if posts > 0 {
                        self.pattern_demand.clear();
                    }
                    let cursor = self.warm.active();
                    if cursor.state == WarmState::Idle {
                        let query = self.query.clone();
                        if let Err(err) = self.dispatch_warm(query, cursor.stride) {
                            self.status = format!("{err:#}");
                        }
                    }
                    ctx.request_repaint();
                }
                Event::KinCrawled {
                    posts,
                    before,
                    complete,
                } => {
                    self.kin_status = if complete {
                        "complete".to_owned()
                    } else {
                        before.map_or_else(
                            || format!("+{posts}"),
                            |before| format!("+{posts}; before #{before}"),
                        )
                    };
                    if self.gallery == GalleryTopology::Grouped {
                        self.nudge_refresh();
                    }
                    ctx.request_repaint();
                }
                Event::Family { serial, mut tree } => {
                    self.pattern_demand.clear();
                    if serial != self.family_serial {
                        continue;
                    }
                    let restore = self.viewer_restore.take();
                    let restored = restore.is_some();
                    let reopen_tree = restore.is_some_and(|session| {
                        session.view == ViewerView::Tree && tree.badge().is_some()
                    });
                    let live_focus = self
                        .viewer_family
                        .as_ref()
                        .map(|family| family.focus)
                        .or_else(|| self.viewer_post.as_ref().map(|post| post.id));
                    let focus = restore
                        .and_then(|session| session.tree_focus)
                        .filter(|focus| tree.node(*focus).is_some())
                        .or(live_focus);
                    if let Some(focus) = focus.filter(|focus| tree.node(*focus).is_some()) {
                        tree.focus = focus;
                        self.viewer_family = Some(tree);
                        if reopen_tree {
                            self.viewer_view = ViewerView::Tree;
                        }
                        if self.viewer_view == ViewerView::Tree {
                            self.viewer_tree_fresh = true;
                        }
                        ctx.request_repaint();
                    }
                    if restored {
                        self.inscribe_session_state();
                    }
                }
                Event::FamilyFault { serial, fault } => {
                    if serial == self.family_serial {
                        if self.viewer_restore.take().is_some() {
                            self.inscribe_session_state();
                        }
                        self.status = format!("family lookup failed: {fault}");
                    }
                }
                Event::TagDefinition {
                    serial,
                    tag,
                    result,
                } => {
                    if self
                        .tag_definitions
                        .get(&tag)
                        .is_some_and(|memo| matches!(memo, TagDefinitionMemo::Pending(found) if *found == serial))
                    {
                        let memo = match result {
                            Ok(definition) => TagDefinitionMemo::Ready(definition),
                            Err(message) => TagDefinitionMemo::Fault {
                                message,
                                born: Instant::now(),
                            },
                        };
                        let _old = self.tag_definitions.insert(tag, memo);
                        ctx.request_repaint();
                    }
                }
                Event::TagDefinitionsCancelled(cancelled) => {
                    for (serial, tag) in cancelled {
                        if self.tag_definitions.get(&tag).is_some_and(
                            |memo| matches!(memo, TagDefinitionMemo::Pending(found) if *found == serial),
                        ) {
                            let _cancelled = self.tag_definitions.remove(&tag);
                        }
                    }
                }
                Event::PostTagsEdited { id, post, result } => {
                    if self.tag_push_inflight == Some(id) {
                        self.tag_push_inflight = None;
                    }
                    if let Some(post) = post {
                        if self
                            .viewer_post
                            .as_ref()
                            .is_some_and(|current| current.id == post.id)
                        {
                            self.viewer_post = Some(*post.clone());
                            self.viewer_tag_groups = None;
                        }
                        if let Some(node) = self
                            .viewer_family
                            .as_mut()
                            .and_then(|tree| tree.nodes.get_mut(&post.id))
                        {
                            node.post = Some(*post);
                        }
                    }
                    match result {
                        Ok(()) => {
                            if self.tag_push_draft.target == Some(id) {
                                self.tag_push_draft.acknowledge();
                                self.push_completion.clear();
                            }
                            self.status = format!("updated tags on post {id}");
                        }
                        Err(message) => {
                            if self.tag_push_draft.target == Some(id) {
                                self.tag_push_draft.notice =
                                    Some(TagPushNotice::Fault(message.clone()));
                            }
                            self.status = format!("tag edit failed: {message}");
                        }
                    }
                    self.pattern_demand.clear();
                    self.nudge_refresh();
                    ctx.request_repaint();
                }
                Event::Suggested { serial, hits } => {
                    if self.query_completion.absorb(serial, &hits)
                        || self.push_completion.absorb(serial, &hits)
                    {
                        ctx.request_repaint();
                    }
                }
                Event::PatternsResolved { serial, expansions } => {
                    if serial == self.pattern_serial {
                        self.pattern_memo
                            .retain(|pattern, _| self.pattern_demand.contains(pattern));
                        for (pattern, matches) in expansions {
                            let _old = self.pattern_memo.insert(pattern, matches);
                        }
                        ctx.request_repaint();
                    }
                }
                Event::Refetched { post } => {
                    if let Some(post) = post {
                        self.pattern_demand.clear();
                        let _was_inflight = self.refetch_inflight.remove(&post.id);
                        if self
                            .viewer_post
                            .as_ref()
                            .is_some_and(|current| current.id == post.id)
                        {
                            self.viewer_post = Some(*post.clone());
                            self.viewer_tag_groups = None;
                        }
                        // A menu open on this post re-derives its tag groups
                        // in place from the healed record.
                        if self.tag_menu.post_id() == Some(post.id)
                            && let Some((_, anchor, _)) = self.tag_menu.view()
                            && let Some((tile, _)) = self.menu_cuts
                        {
                            self.open_tag_menu(&post, anchor, tile);
                        }
                    }
                    self.nudge_refresh();
                    ctx.request_repaint();
                }
                Event::Blade { bucket, blade } => {
                    self.install_blade(ctx, blade, None, BladeKind::Thumb(bucket));
                }
                Event::BladeFault { id, bucket, fault } => {
                    let key = ThumbKey { id, bucket };
                    let _was_inflight = self.thumb_inflight.remove(&key);
                    let _faulted = self.thumb_faults.insert(key);
                    self.status = fault;
                    ctx.request_repaint();
                }
                Event::FullBlade { blade, display } => {
                    self.install_blade(ctx, blade, display, BladeKind::Full);
                }
                Event::FullBladeFault { id, fault } => {
                    let _was_inflight = self.full_inflight.remove(&id);
                    let _was_waiting = self.full_wait.remove(&id);
                    let _faulted = self.full_faults.insert(id);
                    if self.viewer_post.as_ref().is_some_and(|post| post.id == id) {
                        self.status = fault;
                    }
                    ctx.request_repaint();
                }
                Event::MediaSaved { id, path } => {
                    self.status = format!("saved #{id} to {}", path.display());
                    ctx.request_repaint();
                }
                Event::MediaSaveFault { id, fault } => {
                    self.status = format!("save #{id} failed: {fault}");
                    ctx.request_repaint();
                }
                Event::FactsMerged {
                    batches,
                    bytes,
                    groups,
                } => {
                    self.nudge_stats();
                    self.warm_status = format!(
                        "posting merge {batches} batches, {} KiB across {groups} predicates",
                        bytes / 1024
                    );
                    ctx.request_repaint();
                }
                Event::Fault(fault) => {
                    self.status = fault;
                    ctx.request_repaint();
                }
            }
        }
        if self.worker.has_pending_events() {
            ctx.request_repaint();
        }
    }

    fn install_blade(
        &mut self,
        ctx: &egui::Context,
        blade: RgbaBlade,
        display: Option<RgbaBlade>,
        kind: BladeKind,
    ) {
        match kind {
            BladeKind::Thumb(bucket) => {
                let key = ThumbKey {
                    id: blade.id,
                    bucket,
                };
                let _was_inflight = self.thumb_inflight.remove(&key);
                let _was_faulted = self.thumb_faults.remove(&key);
                let _old = self.thumbs.insert(key, blade_texture(ctx, &blade, kind));
            }
            BladeKind::Full => {
                let _was_inflight = self.full_inflight.remove(&blade.id);
                let _was_waiting = self.full_wait.remove(&blade.id);
                let _was_faulted = self.full_faults.remove(&blade.id);
                // A superseded prediction may land after the viewer turns.
                // Admit it only if prediction or actual viewing still protects
                // it from immediate eviction.
                if !self.full_residency.contains(&blade.id) && !self.full_recent.contains(&blade.id)
                {
                    return;
                }
                let texture_blade = display.as_ref().unwrap_or(&blade);
                let _old_texture = self
                    .full
                    .insert(blade.id, blade_texture(ctx, texture_blade, kind));
                let _old_born = self.full_loaded_at.insert(blade.id, Instant::now());
                let _old_rgba = self.full_rgba.insert(blade.id, blade);
            }
        }
        ctx.request_repaint();
    }

    fn grid(&mut self, ui: &mut egui::Ui) -> bool {
        let surface_width = ui.available_width().max(MIN_TILE_EDGE);
        let width = chrome::ScrewScroll::content_width(surface_width);
        let max_cols = (((width + GAP) / (MIN_TILE_EDGE + GAP)) as usize).max(1);
        let cols = usize::from(self.images_per_row.max(1)).min(max_cols);
        self.gallery_columns = cols;
        let tile = tile_edge(width, cols);
        let posts = std::mem::take(&mut self.hit.posts);
        let rows = posts.len().div_ceil(cols);
        let row_height = tile + GAP;
        let mut menu_opened = false;
        let mut visible_rows = 0..0;
        let arena = ui.max_rect();
        self.water.begin(crate::water::Domain::shelf(arena));
        // A center waits for the results that answer the live query: tiles
        // left up while a re-query is in flight would misplace it.
        let answered = self.hit_key == self.live_hit_key();
        let centered = answered
            .then(|| self.gallery_center.take())
            .flatten()
            .and_then(|id| posts.iter().position(|post| post.id == id))
            .map(|slot| {
                let row = slot / cols;
                ((row as f32).mul_add(row_height, (tile - arena.height()) * 0.5)).max(0.0)
            });
        let navigate = self.viewer_post.is_none()
            && !self.guide.is_open()
            && !self.tag_menu.is_open()
            && !self.bench_open
            && !ui.ctx().text_edit_focused()
            && ui.ctx().memory(egui::Memory::top_modal_layer).is_none();
        let offset = centered.or_else(|| {
            navigate
                .then(|| ui.input(ResultMotion::read))
                .flatten()
                .and_then(|motion| motion.scroll_offset(self.gallery_scroll_offset, row_height))
        });
        let scroll = chrome::ScrewScroll::vertical()
            .id_salt("gallery-results")
            .max_width(surface_width)
            .auto_shrink([false, false]);
        let scroll = if let Some(offset) = offset {
            scroll.vertical_scroll_offset(offset)
        } else {
            scroll
        };
        let scroll = scroll.show_rows(ui, row_height, rows, |ui, range| {
            visible_rows = range.clone();
            ui.spacing_mut().item_spacing.x = GAP;
            for row in range {
                let start = row * cols;
                let end = (start + cols).min(posts.len());
                let _row = ui.horizontal(|ui| {
                    for post in &posts[start..end] {
                        let family = self.hit.families.get(&post.id).copied();
                        menu_opened |= self.tile(ui, post, family, tile);
                    }
                });
            }
        });
        crate::witness_anchor!(ui, abv_contract::Target::GalleryContent, scroll.inner_rect);
        crate::witness_anchor!(
            ui,
            abv_contract::Target::GalleryGutter,
            egui::Rect::from_min_max(
                scroll.inner_rect.right_top(),
                scroll.inner_rect.right_bottom() + egui::vec2(surface_width - width, 0.0),
            )
        );
        self.gallery_scroll_offset = scroll.state.offset.y;
        self.gallery_focus = posts
            .get(visible_rows.start.midpoint(visible_rows.end) * cols)
            .map(|post| post.id);
        if posts.is_empty() {
            self.empty_gallery(ui, arena);
        } else {
            self.empty_since = None;
            self.water.set_floor(None);
            self.water.hide_loading();
            self.water.hide_drain();
        }
        let visible_posts = visible_rows.end.saturating_mul(cols).min(posts.len());
        let tail_reached =
            rows > 0 && posts.len().saturating_sub(visible_posts) <= RESULT_TAIL_MARGIN;
        self.prefetch_scroll_thumbs(
            ui.ctx(),
            &posts,
            GridScan {
                cols,
                tile,
                row_height,
                rows,
                visible_rows,
                offset: scroll.state.offset.y,
            },
        );
        self.water.heave(ui.ctx(), scroll.state.offset.y);
        self.hit.posts = posts;
        if tail_reached {
            self.deepen_results();
        }
        menu_opened
    }

    fn tile(
        &mut self,
        ui: &mut egui::Ui,
        post: &PostRecord,
        family: Option<FamilyBadge>,
        tile: f32,
    ) -> bool {
        let mut menu_opened = false;
        let (rect, response) = ui.allocate_exact_size(egui::vec2(tile, tile), egui::Sense::click());
        crate::witness_anchor!(ui, abv_contract::Target::Tile(post.id.0), rect);
        let plate = Plate::flat(rect);
        plate.paint(ui, response.hovered());
        #[cfg(feature = "egui-test")]
        {
            self.tiles.visible += 1;
        }
        match self.thumb(post, tile) {
            Some(ThumbLoad::Ready(texture)) => {
                plate.paint_image(ui, post, &texture);
                #[cfg(feature = "egui-test")]
                {
                    self.tiles.painted += 1;
                }
            }
            Some(ThumbLoad::Loading) => paint_tile_text(ui, rect, "loading"),
            Some(ThumbLoad::Fault) => paint_tile_text(ui, rect, "fault"),
            None => paint_tile_text(ui, rect, "no image"),
        }
        if self.local_favorites.contains(post.id) {
            paint_favorite_badge(ui, rect);
        }
        if let Some(family) = family {
            crate::witness_anchor!(ui, abv_contract::Target::FamilyBadge(post.id.0), rect);
            paint_family_badge(ui, rect, family);
        }
        if response.hovered() {
            self.arm_prefetch(ui.ctx(), post);
            // The lift follows the cursor; the menu's own dim owns the grid
            // while it's open, so don't fight it.
            if !self.tag_menu.is_open() && self.viewer_post.is_none() {
                self.water.hover(post.id, rect);
            }
        }
        // With the tag menu up, a click anywhere only dismisses it; opening
        // the viewer underneath would make the menu feel clingy.
        if response.clicked() && !self.tag_menu.is_open() && self.viewer_post.is_none() {
            self.water.click(rect);
            self.open_full(post);
        }
        if response.secondary_clicked() && self.viewer_post.is_none() {
            if self.tag_menu.post_id() == Some(post.id) {
                // Right-click on the same image toggles its menu away.
                self.close_tag_menu();
            } else if let Some(pos) = response.interact_pointer_pos() {
                self.open_tag_menu(post, pos, rect);
                menu_opened = true;
            }
        }
        menu_opened
    }

    /// Warms the disk cache with the viewer image after a short hover dwell, so
    /// a click lands on bytes that are already local. The dwell keeps casual
    /// mouse sweeps from spraying multi-megabyte downloads.
    fn arm_prefetch(&mut self, ctx: &egui::Context, post: &PostRecord) {
        if !self.prefetch_on_hover
            || self.prefetched.contains(&post.id)
            || self.full_inflight.contains(&post.id)
        {
            return;
        }
        match self.hover_arm {
            Some((armed, since)) if armed == post.id => {
                if since.elapsed() < PREFETCH_DWELL {
                    ctx.request_repaint_after(PREFETCH_DWELL.saturating_sub(since.elapsed()));
                    return;
                }
                self.prefetch_post(post);
            }
            _ => {
                self.hover_arm = Some((post.id, Instant::now()));
                ctx.request_repaint_after(PREFETCH_DWELL);
            }
        }
    }

    fn prefetch_post(&mut self, post: &PostRecord) {
        if self.prefetched.contains(&post.id) || self.full_inflight.contains(&post.id) {
            return;
        }
        let Some(url) = post.viewer_url().map(ToOwned::to_owned) else {
            return;
        };
        self.prefetch_url(post.id, url);
    }

    fn prefetch_url(&mut self, id: PostId, url: String) {
        if self.prefetched.contains(&id) || self.full_inflight.contains(&id) {
            return;
        }
        let _marked = self.prefetched.insert(id);
        if let Err(err) = self.worker.send(Command::Prefetch { id, url: Some(url) }) {
            let _unmarked = self.prefetched.remove(&id);
            self.status = format!("{err:#}");
        }
    }

    fn open_tag_menu(&mut self, post: &PostRecord, anchor: egui::Pos2, tile: egui::Rect) {
        let groups = self.learn_tag_groups(post);
        self.tag_menu = TagMenu::Open {
            post: Box::new(post.clone()),
            anchor,
            groups,
        };
        // Menu half starts at the tile; the overlay overwrites it once painted.
        self.menu_cuts = Some((tile, tile));
    }

    fn learn_tag_groups(&mut self, post: &PostRecord) -> TagGroups {
        let learned = match self.index.tag_kinds(&post.tags) {
            Ok(learned) => learned,
            Err(err) => {
                self.status = format!("{err:#}");
                BTreeMap::new()
            }
        };
        for (tag, kind) in &learned {
            if *kind != TagKind::General {
                let _old = self.tag_kinds.insert(tag.clone(), *kind);
            }
        }
        let groups = tag_palette::grouped(post, |tag| {
            learned
                .get(tag)
                .copied()
                .or_else(|| self.tag_kinds.get(tag).copied())
                .unwrap_or_default()
        });
        // Records absorbed before tag hints existed carry no kinds; one
        // rate-gated refetch heals them, and the open menu updates live.
        if post.tag_hints.is_empty()
            && !self.index.sealed()
            && self.refetch_inflight.insert(post.id)
            && let Err(err) = self.worker.send(Command::Refetch { id: post.id })
        {
            let _was_inflight = self.refetch_inflight.remove(&post.id);
            self.status = format!("{err:#}");
        }
        groups
    }

    fn thumb(&mut self, post: &PostRecord, edge: f32) -> Option<ThumbLoad> {
        let bucket = thumb_bucket(edge);
        let key = ThumbKey {
            id: post.id,
            bucket,
        };
        if let Some(texture) = self.thumbs.get(&key).cloned() {
            return Some(ThumbLoad::Ready(texture));
        }
        if self.thumb_faults.contains(&key) {
            return Some(
                self.resident_thumb(post.id)
                    .map_or(ThumbLoad::Fault, ThumbLoad::Ready),
            );
        }
        let arm = self.arm_thumb(post, edge);
        if let Some(texture) = self.resident_thumb(post.id) {
            return Some(ThumbLoad::Ready(texture));
        }
        match arm {
            ThumbArm::Missing => None,
            ThumbArm::Fault => Some(ThumbLoad::Fault),
            ThumbArm::Armed | ThumbArm::Pending => Some(ThumbLoad::Loading),
        }
    }

    /// Keeps geometry alive while a sharper raster tier is in flight. The
    /// post's canonical aspect owns layout, so replacing this texture cannot
    /// move an edge; it can only add detail.
    fn resident_thumb(&self, id: PostId) -> Option<TextureHandle> {
        [2, 1, 0]
            .into_iter()
            .find_map(|bucket| self.thumbs.get(&ThumbKey { id, bucket }).cloned())
    }

    fn prefetch_scroll_thumbs(
        &mut self,
        ctx: &egui::Context,
        posts: &[PostRecord],
        scan: GridScan,
    ) {
        if posts.is_empty() {
            return;
        }
        let dt = ctx.input(|input| input.stable_dt).clamp(1.0 / 240.0, 0.08);
        let Some(band) = self.thumb_cruise.wake(
            scan.offset,
            ctx.pixels_per_point(),
            dt,
            scan.row_height,
            scan.rows,
            scan.visible_rows,
        ) else {
            return;
        };
        let mut armed = 0;
        for row in band {
            let start = row * scan.cols;
            let end = (start + scan.cols).min(posts.len());
            for post in &posts[start..end] {
                if armed >= THUMB_PREFETCH_BUDGET {
                    return;
                }
                armed += usize::from(self.arm_thumb(post, scan.tile) == ThumbArm::Armed);
            }
        }
    }

    fn arm_thumb(&mut self, post: &PostRecord, edge: f32) -> ThumbArm {
        let bucket = thumb_bucket(edge);
        let key = ThumbKey {
            id: post.id,
            bucket,
        };
        if self.thumbs.contains_key(&key) {
            return ThumbArm::Pending;
        }
        if self.thumb_faults.contains(&key) {
            return ThumbArm::Fault;
        }
        if self.thumb_inflight.contains(&key) {
            return ThumbArm::Pending;
        }
        let Some(url) = post.thumb_url(edge).map(ToOwned::to_owned) else {
            return ThumbArm::Missing;
        };
        let _now_inflight = self.thumb_inflight.insert(key);
        if let Err(err) = self.worker.send(Command::Blade {
            epoch: self.thumb_epoch,
            id: post.id,
            bucket,
            url: Some(url),
        }) {
            let _was_inflight = self.thumb_inflight.remove(&key);
            let _faulted = self.thumb_faults.insert(key);
            self.status = format!("{err:#}");
            return ThumbArm::Fault;
        }
        ThumbArm::Armed
    }

    fn zoom_tiles(&mut self, ctx: &egui::Context) {
        if self.guide.is_open()
            || self.settings.is_open()
            || self.tag_menu.is_open()
            || ctx.memory(|memory| memory.top_modal_layer().is_some())
        {
            return;
        }
        let steps = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                        ..
                    } if modifiers.ctrl => Some(match unit {
                        egui::MouseWheelUnit::Point => delta.y / 120.0,
                        egui::MouseWheelUnit::Line => delta.y,
                        egui::MouseWheelUnit::Page => delta.y * 4.0,
                    }),
                    _ => None,
                })
                .sum::<f32>()
        });
        if steps == 0.0 {
            return;
        }
        let delta = -steps.round() as i32;
        self.images_per_row = (i32::from(self.images_per_row) + delta)
            .clamp(i32::from(MIN_IMAGES_PER_ROW), i32::from(MAX_IMAGES_PER_ROW))
            as u16;
        self.advance_thumb_epoch();
        self.inscribe_durable_state();
        ctx.request_repaint();
    }

    /// Project every durable domain and restart only the clocks whose source
    /// value changed.
    fn inscribe_durable_state(&mut self) {
        self.sync_active_filter();
        self.trail
            .revise(self.filter_selection.clone(), self.query.clone());
        let configuration = self.configuration_projection();
        if let Err(error) = self.configuration.revise(|live| *live = configuration) {
            self.status = format!("configuration change failed: {error:#}");
        }
        let library = filter_bank::project(&self.filters);
        if library != self.observed_filter_library {
            self.observed_filter_library = library;
            self.filter_library_scribe.mark();
        }
        self.session_state_scribe.mark();
    }

    /// Restart only the disposable session-state settlement clock.
    fn inscribe_session_state(&mut self) {
        self.session_state_scribe.mark();
    }

    fn configuration_projection(&self) -> Configuration {
        Configuration {
            font_scale: self.font_scale,
            prefetch_on_hover: self.prefetch_on_hover,
            mirror: MirrorConfig {
                policy: self.mirror_policy,
            },
            danbooru: self.danbooru_config.clone(),
        }
    }

    fn session_state_projection(&self) -> SessionState {
        SessionState {
            closed_folders: self
                .filters
                .shelves
                .iter()
                .filter(|shelf| !shelf.open)
                .map(|shelf| shelf.name.clone())
                .collect(),
            panel_folds: self.panel_folds.clone(),
            filter: self.filter_selection.clone(),
            query: QueryConfig {
                tree: self.query.clone(),
                active_group: self.active_group.clone(),
            },
            sort: self.sort,
            gallery: self.gallery,
            dates: self.date_range.normalized(),
            images_per_row: self.images_per_row,
            water: self.water_mode,
            viewer_tags_open: self.viewer_tags_open,
            viewer: self.viewer_session(),
            trail: self.trail.clone(),
        }
    }

    fn absorb_persistence(&mut self) {
        if let Some(ScribeOutcome::Fault { message, .. }) = self.session_state_scribe.take_outcome()
        {
            self.status = format!("session-state save failed: {message}");
        }
        if let Some(ScribeOutcome::Fault { message, .. }) =
            self.filter_library_scribe.take_outcome()
        {
            self.status = format!("filter-library save failed: {message}");
        }
    }

    fn retire_persistence(&mut self) {
        let library = filter_bank::project(&self.filters);
        if let Err(error) = self.filter_library_scribe.flush(library) {
            self.status = format!("filter-library save failed: {error:#}");
        }
        let session_state = self.session_state_projection();
        if let Err(error) = self.session_state_scribe.flush(session_state) {
            self.status = format!("session-state save failed: {error:#}");
        }
    }

    fn reload_configuration(&mut self) {
        if (self.configuration.fault().is_some() || self.configuration.settled())
            && let Err(error) = self.configuration.request_reload()
        {
            self.status = format!("configuration reload failed: {error:#}");
        }
    }

    fn valve(&self) -> MirrorPolicy {
        valve(&self.index, self.launch_paused, self.mirror_policy)
    }

    /// Adopt a configured policy; a launch hold or a sealed index keeps the
    /// valve shut regardless.
    fn install_mirror_policy(&mut self, policy: MirrorPolicy) {
        let running = self.valve();
        self.mirror_policy = policy;
        self.turn_valve(running);
    }

    /// The user set the policy, which lifts a `--pause-mirror` hold.
    fn command_mirror_policy(&mut self, policy: MirrorPolicy) {
        let running = self.valve();
        self.launch_paused = false;
        self.mirror_policy = policy;
        self.turn_valve(running);
    }

    fn turn_valve(&mut self, running: MirrorPolicy) {
        let valve = self.valve();
        if valve == running {
            return;
        }
        self.worker.set_mirror_policy(valve);
        self.crawl_status = valve_status(&self.index, valve, "crawl waking");
        self.kin_status = valve_status(&self.index, valve, "family index waking");
    }

    fn adopt_configuration(&mut self, ctx: &egui::Context) {
        let configuration = self.configuration.live().clone();
        self.font_scale = configuration.font_scale;
        chrome::set_font_scale(ctx, self.font_scale);
        self.prefetch_on_hover = configuration.prefetch_on_hover;
        self.install_mirror_policy(configuration.mirror.policy);
    }

    fn show_settings(&mut self, ctx: &egui::Context) {
        let path = self.configuration.path().to_owned();
        let fault = self.configuration.fault().map(ToString::to_string);
        let mut prefetch = self.prefetch_on_hover;
        let mut mirror = self.valve().active();
        let mut font_scale = self.font_scale;
        let file = fault.as_deref().map_or_else(
            || SettingsFile::ready(&path),
            |message| SettingsFile::fault(&path, message),
        );
        let file = file
            .reloading(self.configuration.reload_pending())
            .reloadable(self.configuration.fault().is_some() || self.configuration.settled());
        let mut changed = false;
        let mut font_scale_changed = false;
        let mut mirror_changed = false;
        let response = self
            .settings
            .show(ctx, &mut self.water, Some(file), |settings| {
                settings.group("APPEARANCE");
                font_scale_changed |= settings.font_size(&mut font_scale);
                settings.group("BROWSING");
                changed |= settings.boolean(PREFETCH_SETTING, &mut prefetch);
                settings.group("INDEX");
                mirror_changed |= settings.boolean(MIRROR_SETTING, &mut mirror);
            });
        if changed || font_scale_changed || mirror_changed {
            self.font_scale = font_scale;
            if font_scale_changed {
                chrome::set_font_scale(ctx, font_scale);
            }
            self.prefetch_on_hover = prefetch;
            if mirror_changed {
                self.command_mirror_policy(if mirror {
                    MirrorPolicy::Active
                } else {
                    MirrorPolicy::Paused
                });
            }
            self.inscribe_durable_state();
        }
        if response.reload_requested() {
            self.reload_configuration();
        }
    }
}

/// The active-query warmer's lifecycle for the current warm key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WarmState {
    Idle,
    InFlight,
    Exhausted,
}

#[derive(Clone, Copy, Debug)]
struct WarmCursor {
    next_page: u32,
    stride: u32,
    state: WarmState,
}

impl Default for WarmCursor {
    fn default() -> Self {
        Self {
            next_page: 1,
            stride: AUTO_WARM_PAGES,
            state: WarmState::Idle,
        }
    }
}

struct WarmLedger {
    active: WarmKey,
    cursors: HashMap<WarmKey, WarmCursor>,
}

impl WarmLedger {
    fn new(active: WarmKey) -> Self {
        let mut cursors = HashMap::new();
        let _old = cursors.insert(active.clone(), WarmCursor::default());
        Self { active, cursors }
    }

    fn activate(&mut self, key: WarmKey) {
        self.active = key.clone();
        let _cursor = self.cursors.entry(key).or_default();
    }

    fn active_key(&self) -> &WarmKey {
        &self.active
    }

    fn active(&self) -> WarmCursor {
        self.cursors.get(&self.active).copied().unwrap_or_default()
    }

    fn active_mut(&mut self) -> &mut WarmCursor {
        self.cursors.entry(self.active.clone()).or_default()
    }

    fn get_mut(&mut self, key: WarmKey) -> &mut WarmCursor {
        self.cursors.entry(key).or_default()
    }
}

#[derive(Clone, Copy)]
enum BladeKind {
    Thumb(u8),
    Full,
}

enum ThumbLoad {
    Ready(TextureHandle),
    Loading,
    Fault,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ThumbArm {
    Armed,
    Pending,
    Missing,
    Fault,
}

struct GridScan {
    cols: usize,
    tile: f32,
    row_height: f32,
    rows: usize,
    visible_rows: std::ops::Range<usize>,
    offset: f32,
}

impl BladeKind {
    fn texture_prefix(self) -> &'static str {
        match self {
            Self::Thumb(bucket) => match bucket {
                0 => "post-180",
                1 => "post-360",
                _ => "post-720",
            },
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ThumbKey {
    id: PostId,
    bucket: u8,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WarmKey {
    query: String,
    sort: Sort,
}

impl WarmKey {
    fn new(query: &Query, sort: Sort) -> Self {
        Self {
            query: query.to_text(),
            sort,
        }
    }

    fn label(&self) -> String {
        if self.query.is_empty() {
            format!("{} ∅", self.sort.label())
        } else {
            format!("{} {}", self.sort.label(), self.query)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HitKey {
    query: String,
    corpus: Corpus,
    sort: Sort,
    dates: DateRange,
    gallery: GalleryTopology,
}

impl HitKey {
    fn new(
        query: &Query,
        corpus: Corpus,
        sort: Sort,
        dates: DateRange,
        gallery: GalleryTopology,
    ) -> Self {
        Self {
            query: query.to_text(),
            corpus,
            sort,
            dates: dates.normalized(),
            gallery,
        }
    }
}

#[derive(Default)]
struct HitCache {
    slots: Vec<(HitKey, SearchHit)>,
}

impl HitCache {
    fn get(&mut self, key: &HitKey) -> Option<SearchHit> {
        let slot = self.slots.iter().position(|(found, _)| found == key)?;
        let pair = self.slots.remove(slot);
        let hit = pair.1.clone();
        self.slots.insert(0, pair);
        Some(hit)
    }

    fn put(&mut self, key: HitKey, hit: SearchHit) {
        if hit.posts.is_empty() {
            return;
        }
        if let Some(slot) = self.slots.iter().position(|(found, _)| found == &key) {
            let old = self.slots.remove(slot);
            if old.1.horizon > hit.horizon {
                self.slots.insert(0, old);
                return;
            }
        }
        self.slots.insert(0, (key, hit));
        self.slots.truncate(HIT_CACHE_LIMIT);
    }

    fn clear(&mut self) {
        self.slots.clear();
    }
}

struct ActivePrefix {
    body: String,
    negative: bool,
}

fn active_pattern(text: &str) -> Option<std::result::Result<TagPattern, QueryTextError>> {
    if text.ends_with(char::is_whitespace) {
        return None;
    }
    let token = text.split_whitespace().next_back()?;
    let body = token
        .strip_prefix('-')
        .unwrap_or_else(|| token.strip_prefix('+').unwrap_or(token));
    body.strip_prefix('/').map(TagPattern::forge)
}

fn active_prefix(text: &str) -> Option<ActivePrefix> {
    if text.ends_with(char::is_whitespace) {
        return None;
    }
    let token = text.split_whitespace().next_back()?;
    let (negative, body) = match token.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, token.strip_prefix('+').unwrap_or(token)),
    };
    let body = body.trim();
    (!body.is_empty()).then(|| ActivePrefix {
        body: body.to_owned(),
        negative,
    })
}

fn take_completion_cycle(input: &mut egui::InputState) -> Option<GroupCycle> {
    if input.consume_key(egui::Modifiers::SHIFT, egui::Key::Tab) {
        Some(GroupCycle::Backward)
    } else if input.consume_key(egui::Modifiers::NONE, egui::Key::Tab) {
        Some(GroupCycle::Forward)
    } else {
        None
    }
}

/// Veil opacity for an open/closed source: rises gently, falls twice as fast.
fn veil_strength(ctx: &egui::Context, id: &'static str, open: bool) -> f32 {
    ctx.animate_bool_with_time(
        egui::Id::new(id),
        open,
        if open { VEIL_RISE } else { VEIL_FALL },
    )
}

fn tooltip_extent(rects: &[egui::Rect]) -> Option<egui::Rect> {
    rects.iter().copied().reduce(egui::Rect::union)
}

fn posts_changed(old: &[PostRecord], new: &[PostRecord]) -> bool {
    old.len() != new.len()
        || old
            .iter()
            .zip(new)
            .any(|(old, new)| old.id != new.id || old.thumb_url(360.0) != new.thumb_url(360.0))
}

/// Fraction of the shared grid positions whose post actually changed — the
/// pool-thwack energy. Compared over the common prefix only, so growing or
/// trimming the tail (every date scroll, Newest-sorted) reads as zero, while a
/// reorder or re-query that *replaces* tiles reads near one.
fn swap_fraction(old: &[PostRecord], new: &[PostRecord]) -> f32 {
    let common = old.len().min(new.len());
    if common == 0 {
        return 0.0;
    }
    let changed = old
        .iter()
        .zip(new)
        .filter(|(old, new)| old.id != new.id)
        .count();
    changed as f32 / common as f32
}

fn blade_texture(ctx: &egui::Context, blade: &RgbaBlade, kind: BladeKind) -> TextureHandle {
    let image = ColorImage::from_rgba_unmultiplied(blade.size, &blade.rgba);
    ctx.load_texture(
        format!("{}-{}", kind.texture_prefix(), blade.id),
        image,
        TextureOptions::LINEAR,
    )
}

/// One immutable geometry truth for a thumbnail's mat and raster well.
/// Animation may forge a new `Plate`, but no constituent is independently
/// transformed: frame, image, focus, and water all consume this value.
#[derive(Clone, Copy)]
struct Plate {
    rect: egui::Rect,
    well: egui::Rect,
}

impl Plate {
    fn flat(rect: egui::Rect) -> Self {
        Self::dilated(rect, 1.0)
    }

    fn dilated(rect: egui::Rect, dilation: f32) -> Self {
        let rect = egui::Rect::from_center_size(rect.center(), rect.size() * dilation);
        Self {
            rect,
            well: rect.shrink(PLATE_PAD),
        }
    }

    fn paint(self, ui: &egui::Ui, hovered: bool) {
        let radius = egui::CornerRadius::same(TILE_RADIUS);
        let _fill = ui.painter().rect_filled(self.rect, radius, chrome::SURFACE);
        let edge = if hovered {
            chrome::EDGE_STRONG
        } else {
            chrome::EDGE.gamma_multiply(0.55)
        };
        let _stroke = ui.painter().rect_stroke(
            self.rect,
            radius,
            egui::Stroke::new(1.0_f32, edge),
            egui::StrokeKind::Inside,
        );
    }

    fn paint_image(self, ui: &egui::Ui, post: &PostRecord, texture: &TextureHandle) {
        let image = egui::Rect::from_center_size(
            self.well.center(),
            contain(stable_image_size(post, Some(texture)), self.well.size()),
        );
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        let _image = ui
            .painter()
            .image(texture.id(), image, uv, egui::Color32::WHITE);
    }
}

fn paint_tile_text(ui: &egui::Ui, rect: egui::Rect, text: &str) {
    let _text = ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().text_color(),
    );
}

fn paint_family_badge(ui: &egui::Ui, tile: egui::Rect, family: FamilyBadge) {
    let text = format!(
        "◇ {}{}",
        family.posts,
        if family.incomplete { "+" } else { "" }
    );
    paint_tile_badge(ui, tile, text, chrome::TEXT, BadgeCorner::Right);
}

fn paint_favorite_badge(ui: &egui::Ui, tile: egui::Rect) {
    paint_tile_badge(ui, tile, "♥".to_owned(), chrome::HOT, BadgeCorner::Left);
}

#[derive(Clone, Copy)]
enum BadgeCorner {
    Left,
    Right,
}

fn paint_tile_badge(
    ui: &egui::Ui,
    tile: egui::Rect,
    text: String,
    color: egui::Color32,
    corner: BadgeCorner,
) {
    let font = chrome::spatial_font(ui.ctx(), 13.0, egui::FontFamily::Monospace);
    let galley = ui.painter().layout_no_wrap(text, font, color);
    let size = galley.size() + egui::vec2(12.0, 6.0);
    let (min, radius) = match corner {
        BadgeCorner::Left => (
            tile.left_top(),
            egui::CornerRadius {
                nw: TILE_RADIUS,
                ne: 0,
                sw: 0,
                se: 0,
            },
        ),
        BadgeCorner::Right => (
            egui::pos2(tile.right() - size.x, tile.top()),
            egui::CornerRadius {
                nw: 0,
                ne: TILE_RADIUS,
                sw: 0,
                se: 0,
            },
        ),
    };
    let rect = egui::Rect::from_min_size(min, size);
    let _fill = ui.painter().rect_filled(rect, radius, chrome::RAISED);
    let _edge = ui.painter().rect_stroke(
        rect,
        radius,
        egui::Stroke::new(1.0_f32, chrome::EDGE_STRONG),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, color);
}

fn contain(image: egui::Vec2, bounds: egui::Vec2) -> egui::Vec2 {
    contain_at(image, bounds, f32::INFINITY)
}

fn contain_native(image: egui::Vec2, bounds: egui::Vec2) -> egui::Vec2 {
    contain_at(image, bounds, 1.0)
}

fn contain_at(image: egui::Vec2, bounds: egui::Vec2, scale_ceiling: f32) -> egui::Vec2 {
    if image.x <= 0.0 || image.y <= 0.0 {
        return bounds;
    }
    let scale = (bounds.x / image.x)
        .min(bounds.y / image.y)
        .min(scale_ceiling);
    image * scale
}

/// The post record, not whichever raster tier happens to be resident this
/// frame, owns image geometry. Texture swaps must be photometric only.
fn stable_image_size(post: &PostRecord, texture: Option<&TextureHandle>) -> egui::Vec2 {
    if post.width > 0 && post.height > 0 {
        egui::vec2(post.width as f32, post.height as f32)
    } else {
        texture.map_or_else(|| egui::Vec2::splat(720.0), TextureHandle::size_vec2)
    }
}

fn tile_edge(width: f32, columns: usize) -> f32 {
    let columns = columns.max(1);
    let gaps = GAP * columns.saturating_sub(1) as f32;
    ((width - gaps) / columns as f32).max(MIN_TILE_EDGE)
}

fn thumb_bucket(edge: f32) -> u8 {
    if edge > 390.0 {
        2
    } else {
        u8::from(edge > 190.0)
    }
}

fn consume_wheel(ctx: &egui::Context) {
    ctx.input_mut(|input| {
        input
            .events
            .retain(|event| !matches!(event, egui::Event::MouseWheel { .. }));
        input.smooth_scroll_delta = egui::Vec2::ZERO;
    });
}

fn clean_dates(dates: DateRange) -> DateRange {
    dates.normalized().scrub_before(CreatedDay::booru_floor())
}

fn atom_kind(
    index: &Index,
    kinds: &mut HashMap<Tag, TagKind>,
    status: &mut String,
    atom: &QueryAtom,
) -> TagKind {
    let QueryAtom::Tag(tag) = atom else {
        return TagKind::Meta;
    };
    if let Some(kind) = kinds.get(tag) {
        return *kind;
    }
    let kind = match index.tag_kind(tag) {
        Ok(kind) => kind,
        Err(err) => {
            *status = format!("{err:#}");
            TagKind::General
        }
    };
    let _old = kinds.insert(tag.clone(), kind);
    kind
}

impl Drop for Bayonet {
    fn drop(&mut self) {
        self.retire_persistence();
    }
}

impl Bayonet {
    fn paint(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut panels = std::mem::take(&mut self.panels);
        let inspector = eternalist_apps::Inspector::new("filter")
            .scroll_id("filter-scroll")
            .show(ui, |ui| self.left_panel(ui, &mut panels));
        self.panels = panels;
        inspector.agitate(&mut self.water);
        let prior = self.tag_menu.post_id();
        self.tag_menu_rect = None;
        self.tag_palette_overlay(&ctx);
        self.absorb_tag_menu_wheel(&ctx);
        let mut menu_opened = false;
        let mut center_frame = egui::Frame::central_panel(ui.style());
        center_frame.inner_margin.right = 1;
        let _center = egui::CentralPanel::default()
            .frame(center_frame)
            .show(ui, |ui| {
                menu_opened = self.grid(ui);
            });
        if self.tag_menu.post_id() != prior {
            self.tag_menu_rect = None;
            self.tag_palette_overlay(&ctx);
            ctx.request_repaint();
        }
        self.retain_tag_menu(&ctx, menu_opened);
        self.full_frame(&ctx);
    }

    fn command_guide(&mut self, ui: &egui::Ui) {
        let context = if self.viewer_post.is_some() {
            commands::Context::Viewer
        } else {
            commands::Context::Workbench
        };
        let guide_groups = match (context, self.viewer_view) {
            (commands::Context::Viewer, ViewerView::Image) => {
                &commands::IMAGE_VIEWER_GUIDE_GROUPS[..]
            }
            (commands::Context::Viewer, ViewerView::Tree) => {
                &commands::FAMILY_VIEWER_GUIDE_GROUPS[..]
            }
            (commands::Context::Workbench, _) => &commands::WORKBENCH_GUIDE_GROUPS[..],
        };
        let mut guide = std::mem::take(&mut self.guide);
        guide.show(
            ui.ctx(),
            commands::canon(),
            &[context],
            |scope| match scope {
                commands::Context::Workbench => "REFERENCE WORKBENCH",
                commands::Context::Viewer => "IMAGE VIEWER",
            },
            |edict| self.edict_status(edict),
            guide_groups,
        );
        self.guide = guide;
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn warm_frontiers_survive_sort_switches() {
        let score = WarmKey {
            query: "solo".to_owned(),
            sort: Sort::Score,
        };
        let newest = WarmKey {
            query: "solo".to_owned(),
            sort: Sort::Newest,
        };
        let mut warm = WarmLedger::new(score.clone());
        *warm.active_mut() = WarmCursor {
            next_page: 19,
            stride: 3,
            state: WarmState::Idle,
        };
        warm.activate(newest);
        warm.active_mut().next_page = 7;
        warm.activate(score);

        assert_eq!(warm.active().next_page, 19);
        assert_eq!(warm.active().stride, 3);
        warm.activate(WarmKey {
            query: "other".to_owned(),
            sort: Sort::Score,
        });
        assert_eq!(warm.active().next_page, 1);
    }

    #[test]
    fn hit_cache_never_replaces_a_deep_horizon_with_a_shallow_one() {
        let mut query = Query::default();
        assert!(query.push_atom(
            &[],
            QueryAtom::parse("solo").expect("static query atom"),
            TagPolarity::Positive,
        ));
        let key = HitKey::new(
            &query,
            Corpus::All,
            Sort::Score,
            DateRange::default(),
            GalleryTopology::Ungrouped,
        );
        let mut cache = HitCache::default();
        cache.put(
            key.clone(),
            SearchHit {
                posts: vec![test_post(720)],
                horizon: 720,
                tail: SearchTail::Open,
                ..SearchHit::default()
            },
        );
        cache.put(
            key.clone(),
            SearchHit {
                posts: vec![test_post(360)],
                horizon: 360,
                tail: SearchTail::Open,
                ..SearchHit::default()
            },
        );

        let hit = cache.get(&key).expect("cached hit");
        assert_eq!(hit.horizon, 720);
        assert_eq!(hit.posts[0].id, PostId(720));
    }

    fn test_post(id: u32) -> PostRecord {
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
            preview_url: Some("https://example.invalid/image.jpg".to_owned()),
            thumb_360_url: None,
            thumb_720_url: None,
            large_url: None,
            file_url: None,
        }
    }
}
