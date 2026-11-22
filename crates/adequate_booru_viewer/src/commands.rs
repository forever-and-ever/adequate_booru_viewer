use std::sync::OnceLock;

use eternalist_apps::{
    command_guide::{GuideGesture, GuideGroup},
    commands::{
        CommandCanon, CommandScope, CommandSpec, SETTINGS_SHORTCUTS, Shortcut, ShortcutKey,
        ShortcutModifiers,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Edict {
    FocusTagEntry,
    NextQueryGroup,
    PreviousQueryGroup,
    OpenViewerTree,
    ToggleViewerTags,
    ToggleViewerFavorite,
    SaveViewerImage,
    CopyViewerImage,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Context {
    Workbench,
    Viewer,
}

const PREVIOUS_GROUP: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::ALT.plus(ShortcutModifiers::SHIFT),
    ShortcutKey::Character('G'),
)];
const OPEN_VIEWER_TREE: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Character('R'),
)];
const TOGGLE_VIEWER_TAGS: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Character('T'),
)];
const TOGGLE_VIEWER_FAVORITE: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Character('F'),
)];
const SAVE_VIEWER_IMAGE: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Character('S'),
)];
const COPY_VIEWER_IMAGE: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Character('C'),
)];
const BACK: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Backspace,
)];
const FORWARD: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::SHIFT,
    ShortcutKey::Backspace,
)];

const EDICTS: [CommandSpec<Edict, Context>; 10] = [
    CommandSpec::new(
        Edict::FocusTagEntry,
        "query.focus_tag_entry",
        "Focus tag entry",
        CommandScope::Context(Context::Workbench),
    )
    .with_detail("Moves keyboard focus to the active query group's tag entry.")
    .with_mnemonic('F'),
    CommandSpec::new(
        Edict::NextQueryGroup,
        "query.next_group",
        "Next query group",
        CommandScope::Context(Context::Workbench),
    )
    .with_detail("Moves the highlighted insertion point to the next Boolean group.")
    .with_mnemonic('G'),
    CommandSpec::new(
        Edict::PreviousQueryGroup,
        "query.previous_group",
        "Previous query group",
        CommandScope::Context(Context::Workbench),
    )
    .with_detail("Moves the highlighted insertion point to the previous Boolean group.")
    .with_default_shortcuts(&PREVIOUS_GROUP),
    CommandSpec::new(
        Edict::OpenViewerTree,
        "viewer.open_tree",
        "Tree",
        CommandScope::Context(Context::Viewer),
    )
    .with_detail(
        "Opens the current image's family tree; right-clicking the image does the same.",
    )
    .with_default_shortcuts(&OPEN_VIEWER_TREE),
    CommandSpec::new(
        Edict::ToggleViewerTags,
        "viewer.toggle_tags",
        "Tags",
        CommandScope::Context(Context::Viewer),
    )
    .with_detail("Shows or hides the open image's tag drawer.")
    .with_default_shortcuts(&TOGGLE_VIEWER_TAGS),
    CommandSpec::new(
        Edict::ToggleViewerFavorite,
        "viewer.toggle_favorite",
        "Toggle favorite",
        CommandScope::Context(Context::Viewer),
    )
    .with_detail("Adds or removes the open image from local favorites.")
    .with_default_shortcuts(&TOGGLE_VIEWER_FAVORITE),
    CommandSpec::new(
        Edict::SaveViewerImage,
        "viewer.save_image",
        "Save",
        CommandScope::Context(Context::Viewer),
    )
    .with_detail("Saves the open image's original media.")
    .with_default_shortcuts(&SAVE_VIEWER_IMAGE),
    CommandSpec::new(
        Edict::CopyViewerImage,
        "viewer.copy_image",
        "Copy",
        CommandScope::Context(Context::Viewer),
    )
    .with_detail("Copies the open image to the system clipboard.")
    .with_default_shortcuts(&COPY_VIEWER_IMAGE),
    CommandSpec::new(Edict::Back, "trail.back", "Back", CommandScope::Global)
        .with_detail("Returns to the previous filter or query; the mouse back button does the same.")
        .with_default_shortcuts(&BACK),
    CommandSpec::new(Edict::Forward, "trail.forward", "Forward", CommandScope::Global)
        .with_detail(
            "Retraces the filter or query you last went back from; the mouse forward button does the same.",
        )
        .with_default_shortcuts(&FORWARD),
];

const COMPLETION_KEYS: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Tab),
    Shortcut::new(ShortcutModifiers::SHIFT, ShortcutKey::Tab),
];
const ENTER: [Shortcut; 1] = [Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Enter)];
const RETURN_TO_IMAGE: [Shortcut; 3] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Character('R')),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Enter),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Escape),
];
const FAMILY_ARROWS: [Shortcut; 4] = [
    Shortcut::new(ShortcutModifiers::ALT, ShortcutKey::ArrowLeft),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowUp),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowDown),
    Shortcut::new(ShortcutModifiers::ALT, ShortcutKey::ArrowRight),
];
const TREE_ARROWS: [Shortcut; 4] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowLeft),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowUp),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowDown),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowRight),
];
const RESULT_ARROWS: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowLeft),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowRight),
];
const ALTERNATE_RESULT_ARROWS: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::ALT, ShortcutKey::ArrowLeft),
    Shortcut::new(ShortcutModifiers::ALT, ShortcutKey::ArrowRight),
];
const RESULT_ROWS: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::PageUp),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::PageDown),
];
const RESULT_HOME: [Shortcut; 1] = [Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Home)];
const ESCAPE: [Shortcut; 1] = [Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Escape)];
const TOGGLE_INSPECTOR: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::NONE,
    ShortcutKey::Function(9),
)];
const NEXT_INSPECTOR_PANEL: [Shortcut; 1] =
    [Shortcut::new(ShortcutModifiers::CONTROL, ShortcutKey::Tab)];
const PREVIOUS_INSPECTOR_PANEL: [Shortcut; 1] = [Shortcut::new(
    ShortcutModifiers::CONTROL.plus(ShortcutModifiers::SHIFT),
    ShortcutKey::Tab,
)];
const ADJUST_VALUE: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowLeft),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::ArrowRight),
];
const VALUE_BOUNDS: [Shortcut; 2] = [
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Home),
    Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::End),
];

const INSPECTOR_GESTURES: [GuideGesture; 5] = [
    GuideGesture::new(
        "Show or hide Inspector",
        "Conceals or reveals the filter and gallery controls.",
        &TOGGLE_INSPECTOR,
    ),
    GuideGesture::new(
        "Next Inspector panel",
        "Moves focus to the next Inspector panel.",
        &NEXT_INSPECTOR_PANEL,
    ),
    GuideGesture::new(
        "Previous Inspector panel",
        "Moves focus to the previous Inspector panel.",
        &PREVIOUS_INSPECTOR_PANEL,
    ),
    GuideGesture::new(
        "Adjust value",
        "Changes a focused value by one step; hovered values also accept the wheel.",
        &ADJUST_VALUE,
    ),
    GuideGesture::new(
        "Minimum or maximum",
        "Moves a focused value directly to its minimum or maximum.",
        &VALUE_BOUNDS,
    ),
];
const QUERY_GESTURES: [GuideGesture; 3] = [
    GuideGesture::new(
        "Focus tag entry",
        "Slash moves focus here when no text editor already owns typing.",
        &[Shortcut::new(ShortcutModifiers::NONE, ShortcutKey::Slash)],
    ),
    GuideGesture::new(
        "Choose completion",
        "Cycles forward or backward through suggestions while the tag entry owns focus.",
        &COMPLETION_KEYS,
    ),
    GuideGesture::new(
        "Add terms",
        "Adds typed terms to the highlighted group; use -tag to exclude or /pattern to match known regular tags by regexp.",
        &ENTER,
    ),
];
const PIVOT: GuideGesture = GuideGesture::new(
    "Show this tag alone",
    "Click a tag's name in a tag palette or the tag drawer; the active ratings carry over.",
    &[],
);
const GALLERY_GESTURES: [GuideGesture; 6] = [
    GuideGesture::new(
        "Open image",
        "Click a thumbnail to enter the full viewer.",
        &[],
    ),
    GuideGesture::new(
        "Inspect thumbnail tags",
        "Right-click a thumbnail to open its tag palette.",
        &[],
    ),
    PIVOT,
    GuideGesture::new(
        "Adjust gallery density",
        "Use Control+wheel over the gallery, or focus the images-per-row control and use arrows.",
        &[],
    ),
    GuideGesture::new(
        "Navigate result rows",
        "Scrolls exactly one rendered gallery row.",
        &RESULT_ROWS,
    ),
    GuideGesture::new(
        "First result",
        "Returns the gallery to its first row.",
        &RESULT_HOME,
    ),
];
const IMAGE_NAVIGATION_GESTURES: [GuideGesture; 5] = [
    GuideGesture::new(
        "Navigate results",
        "Moves one item through the global result list, including while viewing a family member.",
        &RESULT_ARROWS,
    ),
    GuideGesture::new(
        "Navigate family",
        "Alt+Left/Right moves across the current family level; Up/Down moves to the parent or first child.",
        &FAMILY_ARROWS,
    ),
    GuideGesture::new(
        "Zoom image",
        "Wheel or pinch over the image to zoom toward the pointer, up to the original's full resolution; drag to pan, and double-click to switch between fit and full resolution.",
        &[],
    ),
    PIVOT,
    GuideGesture::new(
        "Close viewer",
        "Returns to the gallery without disturbing the active query.",
        &ESCAPE,
    ),
];
const FAMILY_TREE_GESTURES: [GuideGesture; 4] = [
    GuideGesture::new(
        "Navigate tree",
        "Left/Right moves across the current family level; Up/Down moves to the parent or first child.",
        &TREE_ARROWS,
    ),
    GuideGesture::new(
        "Navigate results",
        "Moves one item through the global result list and returns to the image viewer.",
        &ALTERNATE_RESULT_ARROWS,
    ),
    GuideGesture::new(
        "Return to selected image",
        "Returns from the family tree to its selected image.",
        &RETURN_TO_IMAGE,
    ),
    GuideGesture::new(
        "Move around family tree",
        "Drag to pan and use the wheel to zoom.",
        &[],
    ),
];
const APPLICATION_GESTURES: [GuideGesture; 1] = [GuideGesture::new(
    "Open settings",
    "Open the central application configuration.",
    &SETTINGS_SHORTCUTS,
)];

const INSPECTOR_GUIDE_GROUP: GuideGroup = GuideGroup::new("INSPECTOR", &INSPECTOR_GESTURES);
const QUERY_GUIDE_GROUP: GuideGroup = GuideGroup::new("REFERENCE QUERY", &QUERY_GESTURES);
const GALLERY_GUIDE_GROUP: GuideGroup = GuideGroup::new("GALLERY", &GALLERY_GESTURES);
const IMAGE_NAVIGATION_GUIDE_GROUP: GuideGroup =
    GuideGroup::new("NAVIGATION", &IMAGE_NAVIGATION_GESTURES);
const FAMILY_TREE_GUIDE_GROUP: GuideGroup = GuideGroup::new("FAMILY TREE", &FAMILY_TREE_GESTURES);
const APPLICATION_GUIDE_GROUP: GuideGroup = GuideGroup::new("APPLICATION", &APPLICATION_GESTURES);

pub const WORKBENCH_GUIDE_GROUPS: [GuideGroup; 4] = [
    INSPECTOR_GUIDE_GROUP,
    QUERY_GUIDE_GROUP,
    GALLERY_GUIDE_GROUP,
    APPLICATION_GUIDE_GROUP,
];
pub const IMAGE_VIEWER_GUIDE_GROUPS: [GuideGroup; 2] =
    [IMAGE_NAVIGATION_GUIDE_GROUP, APPLICATION_GUIDE_GROUP];
pub const FAMILY_VIEWER_GUIDE_GROUPS: [GuideGroup; 2] =
    [FAMILY_TREE_GUIDE_GROUP, APPLICATION_GUIDE_GROUP];

pub fn canon() -> &'static CommandCanon<Edict, Context> {
    static CANON: OnceLock<CommandCanon<Edict, Context>> = OnceLock::new();
    CANON.get_or_init(|| CommandCanon::new(&EDICTS))
}
