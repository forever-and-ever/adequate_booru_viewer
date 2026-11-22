use std::{
    env,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use abv_contract::{Completion, TagPush, TagRowAction, Target};
use adequate_booru_viewer::{
    index::Index,
    media,
    model::{Harvest, Kin, PostId, PostRecord, Rating, Tag, TagHint, TagKind},
};
use egui_demo::Showcase;
use egui_tester::{
    AppCommand, Application, ArtifactStem, Backend, Button, Condition, Drag, Error, Frame,
    Graphics, Key, Modifiers, Motion, Network, PixelRegion, Probe, ReactionBudget, Result, Story,
    Testbed, TestbedBuilder, WaylandConfig, WindowQuery, X11Config, demand,
};
use serde::Deserialize;

mod adoption;
mod showcase;

const TITLE: &str = "adequate booru viewer";
fn session_state() -> String {
    format!("xdg/state/{}/slate.toml", abv_contract::product_directory())
}
const BROWSER_RECORD: &str = "effects/danbooru-url";
const EFFECT_POST: u32 = 9_000_001;
const NEXT_POST: u32 = 9_000_000;
const TAIL_POST: u32 = 8_999_995;
const FIXTURE_POSTS: [(u32, i32, u32); 7] = [
    (EFFECT_POST, 42, 7),
    (NEXT_POST, 41, 6),
    (8_999_999, 40, 5),
    (8_999_998, 39, 4),
    (8_999_997, 38, 3),
    (8_999_996, 37, 2),
    (TAIL_POST, 36, 1),
];
const WAIT: Duration = Duration::from_secs(5);
const FILM: &str = "abv-showcase";
const ACCEPTANCE_CONFIG: &[u8] = b"prefetch_on_hover = true\n\n\
    [mirror]\npolicy = \"paused\"\n\n\
    [danbooru.account]\nlogin = \"acceptance\"\napi_key_file = \"danbooru.token\"\n";
const FILTER_LIBRARY: &[u8] = include_bytes!("../fixtures/filters.toml");
const SESSION_STATE: &[u8] = include_bytes!("../fixtures/slate.toml");
/// `TAIL_POST`'s original: a one-pixel checkerboard of two greys, which any
/// scale but one screen pixel per pixel blends, around a red mark 95 pixels
/// square.
const LOUPE_ORIGINAL: &[u8] = include_bytes!("../fixtures/loupe.png");
const LOUPE_SIZE: [u32; 2] = [2400, 1600];
const LOUPE_GREYS: [u8; 2] = [40, 215];
/// The mark's center along each axis of the original.
const LOUPE_MARK: f32 = 0.6;

fn main() -> Result<()> {
    match env::args().nth(1).as_deref() {
        Some("--read-clipboard") => return print_clipboard(),
        Some("--record-browser") => return record_browser(),
        _ => {}
    }
    let cli = Cli::parse()?;
    let helper = acceptance_executable()?;
    let binary = env::var_os("ABV_ACCEPTANCE_BINARY")
        .map(PathBuf::from)
        .map_or_else(|| sibling_binary(&helper), Ok)?;
    let artifacts = cli
        .artifacts
        .or_else(|| env::var_os("ABV_ACCEPTANCE_ARTIFACTS").map(PathBuf::from));
    let mut builder = TestbedBuilder::default().backend(cli.backend);
    if let Some(artifacts) = &artifacts {
        builder = builder.failure_artifacts(artifacts);
    }
    builder.run(|testbed| {
        let harness = Harness {
            testbed,
            binary: &binary,
            helper: &helper,
            artifacts: artifacts.as_deref(),
        };
        match cli.rail {
            Rail::Suite => suite(&harness),
            Rail::Smoke => {
                seed(testbed)?;
                smoke(&harness, cli.backend)
            }
            Rail::Stills(directory) => {
                showcase::perform(testbed, &binary, Showcase::stills(directory)?)
            }
            Rail::Film(directory) => showcase::perform(
                testbed,
                &binary,
                Showcase::film(directory, &ArtifactStem::new(FILM)?)?,
            ),
        }
    })
}

fn suite(harness: &Harness<'_>) -> Result<()> {
    seed(harness.testbed)?;
    query_completion(harness)?;
    reset_durable_state(harness.testbed)?;
    keyboard_contract(harness)?;
    reset_durable_state(harness.testbed)?;
    water_persists(harness)?;
    reset_durable_state(harness.testbed)?;
    viewer_persists(harness)?;
    reset_durable_state(harness.testbed)?;
    native_effects(harness)?;
    reset_durable_state(harness.testbed)?;
    trail_walks(harness)?;
    reset_durable_state(harness.testbed)?;
    loupe_magnifies(harness)?;
    reset_durable_state(harness.testbed)?;
    adoption::legacy_roots_adopted(harness)?;
    println!("abv acceptance passed under {}", harness.testbed.id());
    Ok(())
}

fn query_completion(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let _posts = story.wait(Condition::new(
        "seeded tag bank ready for query completion",
        |state: &Observation| state.result_posts == FIXTURE_POSTS.len(),
    ))?;
    let _focused = story
        .chord(Modifiers::ALT, Key::Character('f'))?
        .until(Condition::new(
            "query entry focused for completion",
            |state: &Observation| state.text_edit_focused,
        ))?;
    let _typed = story.type_text("so")?.next_frame()?;
    let mut focus: Probe<Observation> = app.witness()?.typed();
    let _first = focus.wait_anchor(&app, &completion(Completion::Query, "soft_focus"), WAIT)?;
    let _candidate = focus.wait_anchor(&app, &completion(Completion::Query, "solo"), WAIT)?;
    let _cycled = story.key(Key::Tab)?.next_frame()?;
    let _chosen = story.key(Key::Return)?.next_frame()?;
    let _atom = focus.wait_anchor(&app, &Target::Atom("solo".into()).to_string(), WAIT)?;
    let _focused = story.click(Target::TagEntry)?.next_frame()?;
    let _typed = story.type_text("soft")?.next_frame()?;
    let _candidate = focus.wait_anchor(&app, &completion(Completion::Query, "soft_focus"), WAIT)?;
    let _chosen = story
        .click(completion(Completion::Query, "soft_focus"))?
        .next_frame()?;
    let _atom = focus.wait_anchor(&app, &Target::Atom("soft_focus".into()).to_string(), WAIT)?;
    app.terminate()
}

#[derive(Debug, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the wire observation carries independent UI facts, not a latent state machine"
)]
struct Observation {
    contract: String,
    water: String,
    filter: String,
    result_posts: usize,
    text_edit_focused: bool,
    ui_panel_open: bool,
    query_open: bool,
    active_group: Vec<usize>,
    images_per_row: u16,
    guide_open: bool,
    settings: SettingsObservation,
    prefetch_on_hover: bool,
    mirror_active: bool,
    viewer_tags_open: bool,
    tag_push_ready: bool,
    viewer: Option<ViewerObservation>,
    search: SearchObservation,
    tiles: TilesObservation,
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct ViewerObservation {
    post: u32,
    painted: bool,
    loupe: Option<f32>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
struct SearchObservation {
    requested: u64,
    answered: u64,
}

#[derive(Debug, Deserialize)]
struct TilesObservation {
    visible: u32,
    painted: u32,
}

#[derive(Debug, Deserialize)]
struct SettingsObservation {
    open: bool,
    fault: Option<String>,
    settled: bool,
}

type AbvStory<'app, 'bed> = Story<'app, 'bed, Observation>;

struct Harness<'a> {
    testbed: &'a Testbed,
    binary: &'a Path,
    helper: &'a Path,
    artifacts: Option<&'a Path>,
}

impl<'a> Harness<'a> {
    fn command(&self, witnessed: bool) -> AppCommand {
        let browser = format!("{} --record-browser", self.helper.display());
        let command = AppCommand::new(self.binary)
            .borrow_read_only(self.helper)
            .env("BROWSER", browser)
            .graphics(Graphics::Software)
            .network(Network::Deny)
            .runtime(Duration::from_secs(45));
        if witnessed {
            command.witness("probes/abv.observations")
        } else {
            command
        }
    }

    fn launch(&self, witnessed: bool) -> Result<Application<'a>> {
        self.testbed.launch(self.command(witnessed))
    }

    fn story<'app>(&'a self, app: &'app Application<'a>) -> Result<AbvStory<'app, 'a>> {
        let mut story: AbvStory<'app, 'a> = Story::bind(
            self.testbed,
            app,
            WindowQuery::title_exact(TITLE),
            ReactionBudget::functional(Duration::from_secs(5)),
        )?;
        let ready = story.ready(Duration::from_secs(15))?;
        demand(
            ready.state.contract == abv_contract::UI_FINGERPRINT,
            format!(
                "ABV UI contract mismatch: expected {}, observed {}",
                abv_contract::UI_FINGERPRINT,
                ready.state.contract
            ),
        )?;
        demand(
            ready.state.tag_push_ready,
            "configured Danbooru credentials did not arm tag pushing",
        )?;
        Ok(story)
    }
}

fn smoke(harness: &Harness<'_>, backend: Backend) -> Result<()> {
    match backend {
        Backend::X11(_) => smoke_x11(harness),
        Backend::Wayland(_) => smoke_wayland(harness),
    }
}

fn smoke_x11(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(false)?;
    let session = harness.testbed.x11_session(
        &app,
        WindowQuery::title_exact(TITLE),
        Duration::from_secs(15),
    )?;
    session.focus()?;
    let first = session.capture()?;
    let frame = if visible(&first) {
        first
    } else {
        session.wait_changed(&first, 0.001, 2, Duration::from_secs(15))?
    };
    demand(
        visible(&frame),
        "uninstrumented ABV rendered only black pixels",
    )?;
    app.terminate()
}

fn smoke_wayland(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut witness = app.witness()?.typed::<Observation>();
    let presented = witness.wait_surface_presented(&app, Duration::from_secs(30))?;
    demand(
        presented.state.contract == abv_contract::UI_FINGERPRINT,
        format!(
            "ABV UI contract mismatch: expected {}, observed {}",
            abv_contract::UI_FINGERPRINT,
            presented.state.contract
        ),
    )?;
    app.wait_until(
        Duration::from_secs(30),
        "nonblack pixels on the headless Wayland output",
        || Ok(visible(&harness.testbed.capture_wayland()?)),
    )?;
    app.terminate()
}

fn water_persists(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let _posts = story.wait(Condition::new(
        "full fixture row ready",
        |state: &Observation| state.result_posts == FIXTURE_POSTS.len(),
    ))?;
    let content = story.anchor(Target::GalleryContent)?;
    let gutter = story.anchor(Target::GalleryGutter)?;
    let tail = story.anchor(Target::Tile(TAIL_POST))?;
    // ScrewScroll's gutter is outside `inner_rect`; virtualized tile geometry
    // must be calculated from that content span before the row is allocated.
    demand(
        tail.rect[2] <= content.rect[2],
        "gallery's final tile entered the screw-scroll gutter",
    )?;
    let frame = story.capture()?;
    let outer_gap = f64::from(frame.width()) - f64::from(gutter.rect[2]);
    demand(
        (0.0..=1.0).contains(&outer_gap),
        format!("screw-scroll gutter left a {outer_gap:.2}px outer gap"),
    )?;
    let initial = story.wait(water_is("dry"))?;
    demand(
        initial.state.filter == "harmless screenshot",
        "seeded ABV filter was not restored",
    )?;
    demand(
        !initial.state.text_edit_focused,
        "cold ABV witness began in an incoherent state",
    )?;

    let panel = story.anchor(Target::Panel("ui-controls"))?;
    let (x, y) = panel.center();
    let opened = story.session().click(x, y, Button::Primary)?;
    let _open = story
        .reaction(opened)
        .until(Condition::new("UI recess open", |state: &Observation| {
            state.ui_panel_open
        }))?;
    let dry_frame = story.capture()?;

    let wet = story.anchor(Target::Water(abv_contract::Water::Wet))?;
    let (x, y) = wet.center();
    let selected = story.session().click(x, y, Button::Primary)?;
    let _wet = story.reaction(selected).until(water_is("wet"))?;
    let animated = story
        .session()
        .wait_changed(&dry_frame, 0.001, 2, Duration::from_secs(5))?;
    demand(
        dry_frame.difference(&animated, 2)? > 0.001,
        "wet mode changed the witness but not ABV pixels",
    )?;
    app.wait_until(
        Duration::from_secs(5),
        "wet mode to reach Session State",
        || {
            Ok(harness
                .testbed
                .read_private_to_string(session_state().as_str())
                .is_ok_and(|text| text.contains("water = \"wet\"")))
        },
    )?;
    if let Some(artifacts) = harness.artifacts {
        dry_frame.save_png(artifacts.join("abv-dry.png"))?;
        animated.save_png(artifacts.join("abv-wet.png"))?;
    }
    app.terminate()?;
    drop(story);
    drop(app);

    let restarted = harness.launch(true)?;
    let mut story = harness.story(&restarted)?;
    let _restored = story.wait(water_is("wet"))?;
    let dry = story.anchor(Target::Water(abv_contract::Water::Dry))?;
    let (x, y) = dry.center();
    let selected = story.session().click(x, y, Button::Primary)?;
    let _dry = story.reaction(selected).until(water_is("dry"))?;
    restarted.terminate()?;
    Ok(())
}

fn viewer_persists(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let _posts = story.wait(Condition::new(
        "seeded posts ready for viewer restoration",
        |state: &Observation| state.result_posts == FIXTURE_POSTS.len(),
    ))?;
    let tile = story.anchor(Target::Tile(EFFECT_POST))?;
    let (x, y) = tile.center();
    let opened = story.session().click(x, y, Button::Primary)?;
    let _viewer = story.reaction(opened).until(Condition::new(
        "reference image open",
        |state: &Observation| {
            state
                .viewer
                .is_some_and(|viewer| viewer.post == EFFECT_POST)
        },
    ))?;
    app.wait_until(WAIT, "open viewer identity to reach slate.toml", || {
        Ok(harness
            .testbed
            .read_private_to_string(session_state().as_str())
            .is_ok_and(|text| text.contains(&format!("post = {EFFECT_POST}"))))
    })?;
    app.terminate()?;
    drop(story);
    drop(app);

    let restarted = harness.launch(true)?;
    let mut story = harness.story(&restarted)?;
    let _restored = story.wait(Condition::new(
        "image viewer restored by post identity",
        |state: &Observation| {
            state
                .viewer
                .is_some_and(|viewer| viewer.post == EFFECT_POST)
        },
    ))?;
    let _closed = story.key(Key::Escape)?.until(Condition::new(
        "restored image viewer closed",
        |state: &Observation| state.viewer.is_none(),
    ))?;
    restarted.wait_until(WAIT, "closed viewer to leave slate.toml", || {
        Ok(harness
            .testbed
            .read_private_to_string(session_state().as_str())
            .is_ok_and(|text| !text.contains("[viewer]")))
    })?;
    restarted.terminate()
}

/// A tag name's click shows that tag alone and leaves the saved filter it
/// left whole; Backspace walks back and Shift+Backspace forward.
fn trail_walks(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let whole = |state: &Observation| {
        state.filter == "harmless screenshot" && state.result_posts == FIXTURE_POSTS.len()
    };
    let alone = |state: &Observation| state.filter == "scratch" && state.result_posts == 1;
    let _seeded = story.wait(Condition::new("saved filter shows every post", whole))?;
    let panel = story.anchor(Target::Panel("active-filter"))?;
    let (x, y) = panel.center();
    let unfolded = story.session().click(x, y, Button::Primary)?;
    let _unfolded = story.reaction(unfolded).next_frame()?;
    let tile = story.anchor(Target::Tile(NEXT_POST))?;
    let (x, y) = tile.center();
    let _palette = story.session().click(x, y, Button::Secondary)?;
    let name = story.anchor(Target::TagRow(TagRowAction::Name, "solo".into()))?;
    let (x, y) = name.center();
    let pivoted = story.session().click(x, y, Button::Primary)?;
    let _pivot = story
        .reaction(pivoted)
        .until(Condition::new("solo shown alone", alone))?;
    let _back = story
        .key(Key::Backspace)?
        .until(Condition::new("saved filter back, unrewritten", whole))?;
    if let Some(artifacts) = harness.artifacts {
        story.capture()?.save_png(artifacts.join("abv-trail.png"))?;
    }
    let _forward = story
        .chord(Modifiers::SHIFT, Key::Backspace)?
        .until(Condition::new("pivot retraced", alone))?;
    app.terminate()
}

/// The wheel magnifies the open image about the pointer until one screen
/// pixel shows one pixel of the original, a drag carries the image with the
/// pointer, and a double-click returns to the fit.
fn loupe_magnifies(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let _posts = story.wait(Condition::new(
        "seeded posts ready for the loupe",
        |state: &Observation| state.result_posts == FIXTURE_POSTS.len(),
    ))?;
    let at = |loupe: Option<f32>| {
        move |state: &Observation| {
            state.viewer.is_some_and(|viewer| {
                viewer.post == TAIL_POST && viewer.painted && viewer.loupe == loupe
            })
        }
    };
    let tile = story.anchor(Target::Tile(TAIL_POST))?;
    let (x, y) = tile.center();
    let opened = story.session().click(x, y, Button::Primary)?;
    let _fit = story
        .reaction(opened)
        .until(Condition::new("original painted at fit", at(None)))?;
    let fit = story.anchor(Target::ViewerImage)?.rect;
    let along = |low: f32, high: f32| (low + (high - low) * LOUPE_MARK).round() as i16;
    let mark = (along(fit[0], fit[2]), along(fit[1], fit[3]));
    let _whole = story.scroll(mark, -8)?.until(Condition::new(
        "one screen pixel per original pixel",
        at(Some(1.0)),
    ))?;
    let view = story.anchor(Target::ViewerImage)?.rect;
    let shows = |frame: &Frame, mark| pixel(frame, mark) == [255, 0, 0] && crisp(frame, view);
    let frame = developed(&story, |frame| shows(frame, mark))?;
    if let Some(artifacts) = harness.artifacts {
        frame.save_png(artifacts.join("abv-loupe.png"))?;
    }
    demand(
        pixel(&frame, mark) == [255, 0, 0],
        "the wheel moved the marked point out from under the pointer",
    )?;
    demand(
        crisp(&frame, view),
        "the loupe blended the original's pixels",
    )?;
    let carried = (mark.0 - 150, mark.1 - 100);
    let _panned = story
        .drag_from(mark, carried, Drag::default())?
        .until(Condition::new("panned loupe at rest", at(Some(1.0))))?;
    let frame = developed(&story, |frame| shows(frame, carried))?;
    demand(
        pixel(&frame, carried) == [255, 0, 0],
        "the drag did not carry the image with the pointer",
    )?;
    demand(
        crisp(&frame, view),
        "the panned loupe blended the original's pixels",
    )?;
    let _first = story.click_at(carried, Button::Primary)?.next_frame()?;
    let _fit = story
        .click_at(carried, Button::Primary)?
        .until(Condition::new("double-click returned to the fit", at(None)))?;
    app.terminate()
}

/// The screen once `shows` admits it, or as `WAIT` leaves it. A witnessed
/// pass has been handed to the display server, which shows it a breath later:
/// pixels that must match one are awaited, not taken at once.
fn developed(story: &AbvStory<'_, '_>, shows: impl Fn(&Frame) -> bool) -> Result<Frame> {
    let deadline = Instant::now() + WAIT;
    loop {
        let frame = story.capture()?;
        if shows(&frame) || Instant::now() >= deadline {
            return Ok(frame);
        }
        thread::sleep(Duration::from_millis(16));
    }
}

fn pixel(frame: &Frame, (x, y): (i16, i16)) -> [u8; 3] {
    let at = (y as usize * frame.width() as usize + x as usize) * 4;
    [frame.rgba()[at], frame.rgba()[at + 1], frame.rgba()[at + 2]]
}

/// Whether every pixel of `rect` shows exactly one pixel of the loupe
/// original: a grey of the checkerboard or the mark's red.
fn crisp(frame: &Frame, rect: [f32; 4]) -> bool {
    let [left, top, right, bottom] = rect.map(|edge| edge.round() as i16);
    (top + 2..bottom - 2).all(|y| {
        (left + 2..right - 2).all(|x| {
            let pixel = pixel(frame, (x, y));
            pixel == [255, 0, 0] || LOUPE_GREYS.iter().any(|grey| pixel == [*grey; 3])
        })
    })
}

fn loupe_url() -> String {
    format!("https://example.test/original-{TAIL_POST}.png")
}

fn keyboard_contract(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut focus: Probe<Observation> = app.witness()?.typed();
    let mut story = harness.story(&app)?;
    let initial = story.wait(Condition::new(
        "command guide and reference query closed",
        |state: &Observation| !state.guide_open && !state.query_open,
    ))?;
    let initial_group = initial.state.active_group.clone();

    let name = story.anchor("eternalist.application.name")?.rect;
    let help = story.anchor("eternalist.application.help")?.rect;
    let settings = story.anchor("eternalist.settings.open")?.rect;
    let first_panel = story.anchor(Target::Panel("filter-library"))?.rect;
    demand(
        name[0] < help[0]
            && help[0] < settings[0]
            && name[1] <= help[3]
            && help[1] <= name[3]
            && settings[3] < first_panel[1],
        "application header did not present NAME, Help, Settings above the control panels",
    )?;

    let before = story.capture()?;
    let _opened = story.key(Key::Function(1))?.until(Condition::new(
        "command guide open",
        |state: &Observation| state.guide_open,
    ))?;
    let guide = focus.wait_anchor(&app, "eternalist.command-guide.body", WAIT)?;
    let _presented_after_guide = focus.wait_fresh(&app, WAIT)?;
    let _compositor_margin = focus.wait_fresh(&app, WAIT)?;
    let guide_region = PixelRegion::anchor(&guide);
    let visible = story
        .session()
        .wait_changed_region(&before, guide_region, 0.55, 2, WAIT)?;
    demand(
        before.difference_region(&visible, guide_region, 2)? > 0.55,
        "F1 changed the witness without presenting the generated command guide",
    )?;
    if let Some(artifacts) = harness.artifacts {
        before.save_png(artifacts.join("abv-before-command-guide.png"))?;
        visible.save_png(artifacts.join("abv-command-guide.png"))?;
    }

    let blocked = story
        .chord(Modifiers::ALT, Key::Character('g'))?
        .next_frame()?
        .into_value();
    demand(
        blocked.state.guide_open && blocked.state.active_group == initial_group,
        "Alt+G escaped through the open command guide",
    )?;
    let _closed = story.key(Key::Escape)?.until(Condition::new(
        "command guide closed",
        |state: &Observation| !state.guide_open,
    ))?;
    let _current = focus.read()?;
    let _modal_retired = focus.wait_fresh(&app, WAIT)?;
    let _focus_settled = focus.wait_fresh(&app, WAIT)?;

    let _settings = story.key(Key::Function(2))?.until(Condition::new(
        "settings open",
        |state: &Observation| {
            state.settings.open && state.settings.fault.is_none() && state.settings.settled
        },
    ))?;
    let quarantined = story
        .chord(Modifiers::ALT, Key::Character('f'))?
        .next_frame()?
        .into_value();
    demand(
        quarantined.state.settings.open && !quarantined.state.query_open,
        "Alt+F escaped through the open settings sheet",
    )?;
    demand(
        !quarantined.state.mirror_active,
        "settings story did not inherit the paused mirror projection",
    )?;
    let prefetch = story.anchor("eternalist.settings.entry/prefetch_on_hover")?;
    let (x, y) = prefetch.center();
    let toggled = story.session().click(x, y, Button::Primary)?;
    let _disabled = story.reaction(toggled).until(Condition::new(
        "hover prefetch disabled",
        |state: &Observation| !state.prefetch_on_hover,
    ))?;
    let _font_rail = story
        .tap(
            "eternalist.settings.entry/font_scale",
            Button::Primary,
            Motion::default(),
        )?
        .next_frame()?;
    let _extra_large = story.key(Key::End)?.next_frame()?;
    let _closed = story
        .chord(Modifiers::CTRL, Key::Character(','))?
        .until(Condition::new(
            "settings closed and configuration settled",
            |state: &Observation| !state.settings.open && state.settings.settled,
        ))?;
    app.wait_until(WAIT, "hover prefetch to reach config.toml", || {
        Ok(harness
            .testbed
            .read_private_to_string(format!(
                "xdg/config/{}/config.toml",
                abv_contract::product_directory()
            ))
            .is_ok_and(|text| {
                text.contains("prefetch_on_hover = false")
                    && text.contains("font_scale = \"extra_large\"")
            }))
    })?;

    let _focused = story
        .chord(Modifiers::ALT, Key::Character('f'))?
        .until(Condition::new(
            "reference query opened",
            |state: &Observation| state.query_open,
        ))?;
    let _tag_entry = focus.wait_focus(&app, &Target::TagEntry.to_string(), WAIT)?;
    let deferred = story
        .chord(Modifiers::ALT, Key::Character('g'))?
        .next_frame()?
        .into_value();
    demand(
        deferred.state.active_group == initial_group,
        "query-group command stole a chord from focused text entry",
    )?;

    let _previous_control = story.chord(Modifiers::SHIFT, Key::Tab)?.next_frame()?;
    let query_panel = Target::Panel("reference-query").to_string();
    let _query_header = focus.wait_focus(&app, &query_panel, WAIT)?;
    let _next_control = story.key(Key::Tab)?.next_frame()?;
    let _tag_entry = focus.wait_focus(&app, &Target::TagEntry.to_string(), WAIT)?;

    let _next_panel = story.chord(Modifiers::CTRL, Key::Tab)?.next_frame()?;
    let gallery_panel = Target::Panel("gallery-controls").to_string();
    let _gallery_header = focus.wait_focus(&app, &gallery_panel, WAIT)?;
    let _previous_panel = story
        .chord(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab)?
        .next_frame()?;
    let _query_header = focus.wait_focus(&app, &query_panel, WAIT)?;

    let grouped = story
        .chord(Modifiers::ALT, Key::Character('g'))?
        .until(Condition::new(
            "next query group selected",
            move |state: &Observation| state.active_group != initial_group,
        ))?;
    let cycled_group = grouped.into_value().state.active_group.clone();

    let _opened = story.key(Key::Function(1))?.until(Condition::new(
        "command guide reopened",
        |state: &Observation| state.guide_open,
    ))?;
    let _closed = story.key(Key::Escape)?.until(Condition::new(
        "command guide reclosed",
        |state: &Observation| !state.guide_open,
    ))?;
    let _current = focus.read()?;
    let _modal_retired = focus.wait_fresh(&app, WAIT)?;
    let _focus_restored = focus.wait_fresh(&app, WAIT)?;
    let _query_header = focus.wait_focus(&app, &query_panel, WAIT)?;

    let _next_panel = story.chord(Modifiers::CTRL, Key::Tab)?.next_frame()?;
    let _gallery_header = focus.wait_focus(&app, &gallery_panel, WAIT)?;
    let _opened_gallery = story.key(Key::Return)?.next_frame()?;
    let rail_target = Target::ImagesPerRow.to_string();
    let wheel_point = story.anchor(&gallery_panel)?.center();
    let screen_bottom =
        i16::try_from(story.capture()?.height().saturating_sub(20)).map_err(|_| {
            Error::Verdict {
                detail: "acceptance window is too tall for X11 pointer coordinates".to_owned(),
            }
        })?;
    for _ in 0..4 {
        let (_, y) = story.anchor(&rail_target)?.center();
        if (20..=screen_bottom).contains(&y) {
            break;
        }
        let ticks = if y > screen_bottom { 10 } else { -10 };
        let _scrolled = story.scroll(wheel_point, ticks)?.next_frame()?;
    }
    let settled = story.wait_stable(
        WAIT,
        Duration::from_millis(150),
        "images-per-row rail geometry",
        |frame| frame.anchor(&rail_target).map(|anchor| anchor.rect),
    )?;
    let rail = settled
        .anchor(&rail_target)
        .cloned()
        .ok_or_else(|| Error::Verdict {
            detail: "settled gallery omitted its images-per-row rail".to_owned(),
        })?;
    let (x, y) = rail.center();
    demand(
        (20..=screen_bottom).contains(&y),
        "inspector could not reveal its images-per-row rail",
    )?;
    let clicked = story.session().click(x, y, Button::Primary)?;
    let _clicked = story.reaction(clicked).next_frame()?;
    let _rail_focus = focus.wait_focus(&app, &rail_target, WAIT)?;
    let row_count = focus.read()?.state.images_per_row;
    let expected = row_count.saturating_sub(1);
    let _adjusted = story.key(Key::Left)?.until(Condition::new(
        "focused gallery rail adjusted",
        move |state: &Observation| state.images_per_row == expected,
    ))?;
    demand(
        focus.read()?.state.active_group == cycled_group,
        "gallery adjustment disturbed the selected query group",
    )?;

    let tile = story.anchor(Target::Tile(EFFECT_POST))?;
    let (x, y) = tile.center();
    let opened = story.session().click(x, y, Button::Primary)?;
    let _opened = story.reaction(opened).next_frame()?;
    let _viewer = focus.wait_anchor(&app, &Target::ViewerSurface.to_string(), WAIT)?;
    let controls = [
        abv_contract::ViewerControl::Danbooru,
        abv_contract::ViewerControl::Close,
        abv_contract::ViewerControl::Favorite,
        abv_contract::ViewerControl::Save,
        abv_contract::ViewerControl::Copy,
        abv_contract::ViewerControl::Tags,
        abv_contract::ViewerControl::Tree,
        abv_contract::ViewerControl::Next,
        abv_contract::ViewerControl::Danbooru,
    ];
    let first = Target::ViewerControl(controls[0]).to_string();
    let _entered = story.key(Key::Tab)?.next_frame()?;
    let _entry = focus.wait_focus(&app, &first, WAIT)?;
    for control in &controls[1..] {
        let _next = story.key(Key::Tab)?.next_frame()?;
        let target = Target::ViewerControl(*control).to_string();
        let _focused = focus.wait_focus(&app, &target, WAIT)?;
    }

    app.terminate()
}

fn native_effects(harness: &Harness<'_>) -> Result<()> {
    let app = harness.launch(true)?;
    let mut story = harness.story(&app)?;
    let _post = story.wait(Condition::new(
        "seeded reference post visible",
        |state: &Observation| state.result_posts == FIXTURE_POSTS.len(),
    ))?;

    let _focused = story
        .chord(Modifiers::ALT, Key::Character('f'))?
        .until(Condition::new(
            "tag entry focused for native clipboard story",
            |state: &Observation| state.text_edit_focused,
        ))?;
    let _typed = story.type_text("clipboard_probe")?.next_frame()?;
    let _selected = story
        .chord(Modifiers::CTRL, Key::Character('a'))?
        .next_frame()?;
    let _copied = story
        .chord(Modifiers::CTRL, Key::Character('c'))?
        .next_frame()?;
    let clipboard = clipboard_text(harness)?;
    demand(
        clipboard == "clipboard_probe",
        format!("Ctrl+C copied `{clipboard}` instead of the tag entry"),
    )?;

    let tile = story.anchor(Target::Tile(EFFECT_POST))?;
    let (x, y) = tile.center();
    let _opened = story.session().click(x, y, Button::Primary)?;
    let link_target = Target::DanbooruLink(EFFECT_POST).to_string();
    let geometry_target = Target::ViewerSurface.to_string();
    let geometry_quiet = Duration::from_millis(500);
    let settled = story.wait_stable(
        Duration::from_secs(5),
        geometry_quiet,
        "viewer image geometry",
        |frame| frame.anchor(&geometry_target).map(|anchor| anchor.rect),
    )?;
    demand(
        !settled.state.viewer_tags_open,
        "seeded viewer unexpectedly began with its tag drawer open",
    )?;
    let initial_rect = settled
        .anchor(&geometry_target)
        .map(|anchor| anchor.rect)
        .ok_or_else(|| Error::Verdict {
            detail: "initial viewer frame omitted its image surface".to_owned(),
        })?;
    let mut focus: Probe<Observation> = app.witness()?.typed();
    let tree_control = Target::ViewerControl(abv_contract::ViewerControl::Tree).to_string();
    let _tree_ready = focus.wait_anchor(&app, &tree_control, Duration::from_secs(5))?;
    let _tree = story.click(&tree_control)?.next_frame()?;
    let family_node = Target::FamilyNode(EFFECT_POST).to_string();
    let _tree_open = focus.wait_anchor(&app, &family_node, Duration::from_secs(5))?;
    let _tree_right = story.key(Key::Right)?.next_frame()?;
    let _tree_retained = focus.wait_anchor(&app, &family_node, Duration::from_secs(5))?;
    let _tree_home = story.key(Key::Home)?.next_frame()?;
    let _tree_retained = focus.wait_anchor(&app, &family_node, Duration::from_secs(5))?;
    let _image = story.key(Key::Escape)?.next_frame()?;
    let tag_control = Target::ViewerControl(abv_contract::ViewerControl::Tags).to_string();
    let _image_open = focus.wait_anchor(&app, &tag_control, Duration::from_secs(5))?;
    let _tree = story.key(Key::Character('r'))?.next_frame()?;
    let _tree_open = focus.wait_anchor(&app, &family_node, Duration::from_secs(5))?;
    let _image = story.key(Key::Character('r'))?.next_frame()?;
    let _image_open = focus.wait_anchor(&app, &tag_control, Duration::from_secs(5))?;
    let _tree = story.key(Key::Character('r'))?.next_frame()?;
    let _tree_open = focus.wait_anchor(&app, &family_node, Duration::from_secs(5))?;
    let _next = story.chord(Modifiers::ALT, Key::Right)?.next_frame()?;
    let next_link = Target::DanbooruLink(NEXT_POST).to_string();
    let _next_open = focus.wait_anchor(&app, &next_link, Duration::from_secs(5))?;
    let _returned = story.key(Key::Left)?.next_frame()?;
    let _effect_open = focus.wait_anchor(&app, &link_target, Duration::from_secs(5))?;
    let _tags = story.key(Key::Character('t'))?.until(Condition::new(
        "viewer tag drawer open",
        |state: &Observation| state.viewer_tags_open,
    ))?;
    let opened = story.wait_stable(
        Duration::from_secs(5),
        geometry_quiet,
        "viewer image geometry with tag drawer",
        |frame| {
            frame
                .state
                .viewer_tags_open
                .then(|| frame.anchor(&geometry_target).map(|anchor| anchor.rect))
                .flatten()
                .filter(|rect| *rect != initial_rect)
        },
    )?;
    let open_rect = opened
        .anchor(&geometry_target)
        .map(|anchor| anchor.rect)
        .ok_or_else(|| Error::Verdict {
            detail: "open tag drawer frame omitted its image surface".to_owned(),
        })?;
    let toolbar = opened
        .anchor(&Target::ViewerToolbar.to_string())
        .ok_or_else(|| Error::Verdict {
            detail: "open viewer omitted its toolbar geometry".to_owned(),
        })?;
    let tag_drawer = opened
        .anchor(&Target::TagDrawer.to_string())
        .ok_or_else(|| Error::Verdict {
            detail: "open viewer omitted its tag-drawer geometry".to_owned(),
        })?;
    demand(
        (toolbar.rect[2] - tag_drawer.rect[2]).abs() <= 1.0,
        format!(
            "viewer toolbar and tag drawer diverged: {:?} versus {:?}",
            toolbar.rect, tag_drawer.rect
        ),
    )?;
    let _entry_ready =
        focus.wait_anchor(&app, &Target::TagPush(TagPush::Field).to_string(), WAIT)?;
    let _focused = story.click(Target::TagPush(TagPush::Field))?.next_frame()?;
    let _typed = story.type_text("so")?.next_frame()?;
    let _first = focus.wait_anchor(&app, &completion(Completion::TagPush, "soft_focus"), WAIT)?;
    let _completion = focus.wait_anchor(&app, &completion(Completion::TagPush, "solo"), WAIT)?;
    let _cycled = story.key(Key::Tab)?.next_frame()?;
    let _staged = story.key(Key::Return)?.next_frame()?;
    let _pending = focus.wait_anchor(&app, &Target::PendingTag("solo".into()).to_string(), WAIT)?;
    let _focused = story.click(Target::TagPush(TagPush::Field))?.next_frame()?;
    let _typed = story.type_text("soft")?.next_frame()?;
    let _completion =
        focus.wait_anchor(&app, &completion(Completion::TagPush, "soft_focus"), WAIT)?;
    let _staged = story
        .click(completion(Completion::TagPush, "soft_focus"))?
        .next_frame()?;
    let _pending = focus.wait_anchor(
        &app,
        &Target::PendingTag("soft_focus".into()).to_string(),
        WAIT,
    )?;
    let _pushed = story
        .click(Target::TagPush(TagPush::Export))?
        .next_frame()?;
    let _fault = focus.wait_anchor(&app, &Target::TagPush(TagPush::Fault).to_string(), WAIT)?;
    let _pending = focus.wait_anchor(&app, &Target::PendingTag("solo".into()).to_string(), WAIT)?;
    if let Some(artifacts) = harness.artifacts {
        story
            .capture()?
            .save_png(artifacts.join("abv-tag-push-fault.png"))?;
    }
    let _tags = story.key(Key::Character('t'))?.until(Condition::new(
        "viewer tag drawer closed",
        |state: &Observation| !state.viewer_tags_open,
    ))?;
    let settled = story.wait_stable(
        Duration::from_secs(5),
        geometry_quiet,
        "viewer image geometry after closing tag drawer",
        |frame| {
            (!frame.state.viewer_tags_open)
                .then(|| frame.anchor(&geometry_target).map(|anchor| anchor.rect))
                .flatten()
                .filter(|rect| *rect == initial_rect && *rect != open_rect)
        },
    )?;
    let link = settled
        .anchor(&link_target)
        .cloned()
        .ok_or_else(|| Error::Verdict {
            detail: "settled viewer frame omitted its Danbooru link".to_owned(),
        })?;
    if let Some(artifacts) = harness.artifacts {
        story
            .capture()?
            .save_png(artifacts.join("abv-native-effects.png"))?;
    }

    let (x, y) = link.center();
    let _opened = story.session().click(x, y, Button::Primary)?;
    app.wait_until(Duration::from_secs(5), "Danbooru URL dispatch", || {
        Ok(harness.testbed.read_private(BROWSER_RECORD).is_ok())
    })?;
    let opened = harness.testbed.read_private_to_string(BROWSER_RECORD)?;
    let expected = format!("https://danbooru.donmai.us/posts/{EFFECT_POST}");
    demand(
        opened == expected,
        format!("Danbooru link dispatched `{opened}` instead of `{expected}`"),
    )?;
    app.terminate()
}

fn clipboard_text(harness: &Harness<'_>) -> Result<String> {
    let reader = harness.testbed.launch(
        AppCommand::new(harness.helper)
            .arg("--read-clipboard")
            .network(Network::Deny)
            .runtime(Duration::from_secs(5)),
    )?;
    let exit = reader.wait(Duration::from_secs(5))?;
    demand(
        exit.success(),
        format!("clipboard reader failed: {}", exit.stderr.trim()),
    )?;
    Ok(exit.stdout.trim_end().to_owned())
}

fn completion(entry: Completion, tag: &'static str) -> String {
    Target::Completion(entry, tag.into()).to_string()
}

fn water_is(expected: &'static str) -> Condition<Observation> {
    Condition::new(
        format!("water mode {expected}"),
        move |state: &Observation| state.water == expected,
    )
}

fn visible(frame: &Frame) -> bool {
    let pixels = frame.rgba().as_chunks::<4>().0.iter();
    let total = pixels.len();
    let painted = pixels.filter(|pixel| pixel[..3] != [0, 0, 0]).count();
    painted > total / 4
}

fn seed(testbed: &Testbed) -> Result<()> {
    reset_durable_state(testbed)?;
    let data =
        testbed.create_private_dir(format!("xdg/data/{}", abv_contract::product_directory()))?;
    let index = Index::forge(&data.join("index.redb")).map_err(|error| Error::Verdict {
        detail: format!("create acceptance index: {error:#}"),
    })?;
    let tags = ["blue_hair", "red_eyes", "1girl", "looking_at_viewer"]
        .into_iter()
        .map(|tag| {
            Tag::forge(tag).ok_or_else(|| Error::Verdict {
                detail: format!("invalid acceptance tag `{tag}`"),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut next_tags = tags.clone();
    next_tags.push(Tag::forge("solo").ok_or_else(|| Error::Verdict {
        detail: "invalid acceptance completion tag `solo`".to_owned(),
    })?);
    next_tags.push(Tag::forge("soft_focus").ok_or_else(|| Error::Verdict {
        detail: "invalid acceptance completion tag `soft_focus`".to_owned(),
    })?);
    let hints = tags
        .iter()
        .cloned()
        .map(|tag| TagHint::new(tag, TagKind::General))
        .collect::<Vec<_>>();
    let next_hints = next_tags
        .iter()
        .cloned()
        .map(|tag| TagHint::new(tag, TagKind::General))
        .collect::<Vec<_>>();
    let harvests = FIXTURE_POSTS.map(|(id, score, favs)| {
        let completion = id == NEXT_POST;
        Harvest {
            post: PostRecord {
                id: PostId(id),
                rating: Rating::General,
                score,
                favs,
                width: if id == TAIL_POST { LOUPE_SIZE[0] } else { 640 },
                height: if id == TAIL_POST { LOUPE_SIZE[1] } else { 480 },
                created_at: "2026-08-11T00:00:00Z".to_owned(),
                tags: if completion {
                    next_tags.clone()
                } else {
                    tags.clone()
                },
                tag_hints: if completion {
                    next_hints.clone()
                } else {
                    hints.clone()
                },
                preview_url: Some(format!("https://example.test/reference-{id}.jpg")),
                thumb_360_url: None,
                thumb_720_url: None,
                large_url: None,
                file_url: (id == TAIL_POST).then(loupe_url),
            },
            kin: Kin {
                id: PostId(id),
                parent: None,
                has_children: id == EFFECT_POST,
            },
        }
    });
    index
        .absorb_harvest(&harvests)
        .map_err(|error| Error::Verdict {
            detail: format!("seed acceptance index: {error:#}"),
        })?;
    let original = media::cache_path(Path::new(""), PostId(TAIL_POST), &loupe_url());
    let _original = testbed.write_private(
        format!(
            "xdg/cache/{}/media/{}",
            abv_contract::product_directory(),
            original.display()
        ),
        LOUPE_ORIGINAL,
    )?;
    let _effects = testbed.create_private_dir("effects")?;
    Ok(())
}

fn reset_durable_state(testbed: &Testbed) -> Result<()> {
    let _config = testbed.write_private(
        format!(
            "xdg/config/{}/config.toml",
            abv_contract::product_directory()
        ),
        ACCEPTANCE_CONFIG,
    )?;
    let _token = testbed.write_private(
        format!(
            "xdg/config/{}/danbooru.token",
            abv_contract::product_directory()
        ),
        b"acceptance-token\n",
    )?;
    let _filters = testbed.write_private(
        format!(
            "xdg/data/{}/filters.toml",
            abv_contract::product_directory()
        ),
        FILTER_LIBRARY,
    )?;
    let _session_state = testbed.write_private(session_state().as_str(), SESSION_STATE)?;
    Ok(())
}

fn print_clipboard() -> Result<()> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| Error::Verdict {
        detail: format!("open system clipboard: {error}"),
    })?;
    let text = clipboard.get_text().map_err(|error| Error::Verdict {
        detail: format!("read system clipboard: {error}"),
    })?;
    println!("{text}");
    Ok(())
}

fn record_browser() -> Result<()> {
    let url = env::args().nth(2).ok_or_else(|| Error::Verdict {
        detail: "browser recorder received no URL".to_owned(),
    })?;
    let path = Testbed::guest_path(BROWSER_RECORD);
    std::fs::write(&path, url).map_err(|source| Error::Io {
        operation: "record browser URL",
        path,
        source,
    })
}

fn acceptance_executable() -> Result<PathBuf> {
    env::current_exe().map_err(|source| Error::Io {
        operation: "resolve acceptance executable",
        path: PathBuf::from("<current executable>"),
        source,
    })
}

fn sibling_binary(executable: &Path) -> Result<PathBuf> {
    executable
        .parent()
        .map(|parent| parent.join("abv"))
        .ok_or_else(|| Error::Verdict {
            detail: "acceptance executable has no sibling directory".to_owned(),
        })
}

struct Cli {
    artifacts: Option<PathBuf>,
    rail: Rail,
    backend: Backend,
}

/// Which take one invocation performs.
enum Rail {
    Suite,
    Smoke,
    /// `--stills DIR`: the showcase, developing its stills.
    Stills(PathBuf),
    /// `--film DIR`: the showcase, also recording its film.
    Film(PathBuf),
}

impl Cli {
    fn parse() -> Result<Self> {
        let mut args = env::args_os().skip(1);
        let mut artifacts = None;
        let mut rail = None;
        let mut backend = Backend::X11(X11Config::default());
        while let Some(argument) = args.next() {
            match argument.to_str() {
                Some("--artifacts") => {
                    artifacts = Some(PathBuf::from(args.next().ok_or_else(|| {
                        Error::Verdict {
                            detail: "--artifacts requires a path".to_owned(),
                        }
                    })?));
                }
                Some(flag @ ("--smoke" | "--stills" | "--film")) => {
                    if rail.is_some() {
                        return Err(Error::Verdict {
                            detail: "--smoke, --stills, and --film exclude each other".to_owned(),
                        });
                    }
                    rail = Some(if flag == "--smoke" {
                        Rail::Smoke
                    } else {
                        let directory =
                            PathBuf::from(args.next().ok_or_else(|| Error::Verdict {
                                detail: format!("{flag} requires a directory"),
                            })?);
                        if flag == "--stills" {
                            Rail::Stills(directory)
                        } else {
                            Rail::Film(directory)
                        }
                    });
                }
                Some("--backend") => {
                    let value = args.next().ok_or_else(|| Error::Verdict {
                        detail: "--backend requires x11 or wayland".to_owned(),
                    })?;
                    backend = match value.to_str() {
                        Some("x11") => Backend::X11(X11Config::default()),
                        Some("wayland") => Backend::Wayland(WaylandConfig::default()),
                        Some(value) => {
                            return Err(Error::Verdict {
                                detail: format!(
                                    "unknown acceptance backend `{value}`; expected x11 or wayland"
                                ),
                            });
                        }
                        None => {
                            return Err(Error::Verdict {
                                detail: "acceptance backend must be valid Unicode".to_owned(),
                            });
                        }
                    };
                }
                Some(flag) => {
                    return Err(Error::Verdict {
                        detail: format!("unknown acceptance option `{flag}`"),
                    });
                }
                None => {
                    return Err(Error::Verdict {
                        detail: "acceptance options must be valid Unicode".to_owned(),
                    });
                }
            }
        }
        let rail = rail.unwrap_or(Rail::Suite);
        if matches!(backend, Backend::Wayland(_)) && !matches!(rail, Rail::Smoke) {
            return Err(Error::Verdict {
                detail: "Wayland admits launch-and-capture smoke only; native stories require X11"
                    .to_owned(),
            });
        }
        Ok(Self {
            artifacts,
            rail,
            backend,
        })
    }
}
