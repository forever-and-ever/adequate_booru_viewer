## adequate booru viewer

a booru viewer that is somewhat adequate

1. it's very very very fast
2. tag boolean algebra. nest up to 8. powerful.

3. *it's wet!!!*

like really, really, soaking wet. drenched.

what else do you need?

maybe it has easter eggs if I wasn't too lazy.

and no, it's not an organizer.

### install

linux (Rust 1.98.0+):

```sh
cargo install adequate_booru_viewer   # gives you the `abv` binary
```

you also want a Vulkan driver and either X11 or Wayland libraries (your
distro's Mesa/Vulkan ICD and libxkbcommon).

releases also carry an unsigned universal macOS disk image and an unsigned
64-bit current-user Windows installer. Gatekeeper or SmartScreen may require an
explicit first-launch override.

first launch starts an anonymous, read-only, persistent danbooru mirror which may
grow to tens of gibibytes. pause it under `INDEX STATUS`; closing `abv` stops it.
media bytes remain disposable cache.

releases through 1.3.16 kept their files in directories named
`adequate_booru_viewer`; 1.3.17–1.3.19 started over in empty
`adequate-booru-viewer` ones beside them. on launch `abv` moves the old
configuration, data, and state directories to the new names together,
replacing new ones that hold no files. if any new one already holds files, it
moves none of them and names each conflict under `INDEX STATUS` and on stderr:
to adopt the old installation, quit `abv`, move those new directories aside,
and relaunch. the old cache follows alone when the new one holds no files.
while either index is open in another process, `abv` moves nothing; any other
failure is reported the same way, with every completed move undone.

optional post-tag editing uses a Danbooru login and an API key stored in a
separate file. On Linux, add this to
`~/.config/adequate-booru-viewer/config.toml`:

```toml
[danbooru.account]
login = "example_user"
api_key_file = "/home/example/security/danbooru.token"
```

The file contains only the API key. ABV loads it at startup; each push first
reads the current post, then reports any rejected credential or permission.
The anonymous mirror never receives the credential. Relative key paths resolve
beside `config.toml`.

Saved filters use a small Boolean language rather than exposing the editor's
tree representation:

```toml
[[filter]]
name = "general rating"
query = "rating:g"

[[folder]]
name = "eyes"

[[folder.filter]]
name = "visible blue eyes"
query = "blue_eyes AND ~(closed_eyes OR /(^|_)covered_eyes$/)"
```

`~`, `AND`, `XOR`, and `OR` bind in that order; parentheses override
precedence. Operators are uppercase, while tags and `rating:*` atoms are
lowercase. Regexp atoms use `/pattern/`. An empty query matches everything.
`XOR` retains ABV's selection-group meaning: exactly one operand must match.
An unfinished group keeps its operator: `(OR)` is empty and `(OR solo)` has
one child. Use `TAG":)"` for a tag that looks like syntax or `REGEX"end\\"`
for a pattern ending in a literal backslash. Double a quote inside either
quoted form.
Older generated filter trees migrate atomically on load.

the release-tested native coordinates are Linux/X11, Linux/Wayland, macOS on
Apple and Intel silicon, and 64-bit Windows. `abv --pause-mirror` starts with
the mirror valve closed for deterministic or disconnected work.
`abv --sealed-index PATH` browses the index at `PATH` read-only: nothing
crawls, warms, hydrates, or edits it or the kin atlas beside it, and a writer
elsewhere locks it out. Only those two files are sealed: configuration, Session
State, the Filter Library, local favorites, and the media cache stay writable,
and a first run still seeds configuration, the Filter Library, and Session
State. A sealed launch leaves directories from releases through 1.3.16
where they are.

### keyboard

press `F1` or `?` for the generated command guide. `Tab` and `Shift+Tab` move
within the active inspector panel; physical `Control+Tab` and
`Control+Shift+Tab` cross panels. `Alt+F` focuses the tag entry, `Alt+G` selects
the next Boolean group, and `Alt+Shift+G` selects the previous one. Completion
suggestions retain local `Tab` and `Shift+Tab` while the tag entry owns them.

Clicking a tag's name in a tag palette or the tag drawer shows that tag alone,
under the active ratings. The crumbs in the active filter panel trace each such
pivot and every filter you load; `Backspace` walks back along them and
`Shift+Backspace` forward, as do the mouse's back and forward buttons, whenever
no text entry has focus.

`F9` conceals or reveals the Inspector. In the gallery, `PageUp` and `PageDown`
move exactly one row and `Home` returns to the first row. The full viewer uses
`T` for its tag drawer, `R` for the family tree, Left and Right for global
results, Alt+Left and Alt+Right for family peers, and Up and Down for the parent
or first child. Inside the tree, plain arrows navigate the family and Alt+Left
or Alt+Right returns to global-result navigation. `R`, Enter, or Escape returns
to the selected image; Escape from the image closes the viewer. Over the image,
the wheel or a pinch zooms toward the pointer, from the fit up to one screen
pixel per pixel of the original; a drag then pans, and a double-click switches
between the fit and full resolution. The guide is
modal: application commands and panel traversal remain dormant until it
closes, then the prior focus target is restored.

`F2` opens application settings; `Control+,` does the same on Linux and
Windows, while `Command+,` is the macOS form. Hover prefetch and the background
mirror share this central sheet with their contextual controls. The sheet names
the XDG configuration file, reports invalid or unknown TOML keys without
overwriting their source, and offers an explicit reload after repair.

### architecture

ABV owns booru semantics, indexing, workers, configuration, its Filter Library,
typed command consequences, and its gallery and viewer. `eternalist-apps` supplies the
one-window native lifecycle and the logical Inspector, Cabinet, LivingWait,
CommandGuide, CommandCanon, and PanelNavigator assemblies. Brass Poolrooms
owns the physical controls, material language, and living water. The
saved-filter active card and immutable local-favorites row remain
product-specific; the reorderable, one-level foldered filter collection uses
the shared Cabinet law.

The Filter Library is user-owned product data under XDG data; configuration
contains only small human-edited settings, and Session State contains disposable
workbench ephemera. Persistence settlement and the crawl refresh gates are semantic service
deadlines, independent of rendering. Strict, format-preserving configuration
crosses the Eternalist configuration ledger; disposable workbench state crosses
its own background scribe. Visual fades, recoils, and hover dwell alone retain
repaint timing.

Native acceptance lives here because its fixtures, semantic targets, and
verdicts are product behavior. `scripts/test-gui` first proves an ordinary
uninstrumented launch, then drives the optimized witnessed binary in private
X11, XDG, process, network, and software-graphics namespaces. It proves the
seeded filter, generated help pixels, modal containment, keyboard-only panel
and query movement, focused rail adjustment, rendered dry-to-wet transition,
independent Filter Library and Session State recovery, water and open-viewer
restoration across restart, explicit viewer dismissal, native clipboard copy,
and browser dispatch. `scripts/test-wayland` owns the narrower native launch,
first-present, typed-witness, and nonblack compositor-capture gate.

The showcase is a separate rail, never a verdict: `abv-acceptance --stills DIR`
performs the presentation score against your own mirror, sealed and borrowed
read-only, with general-rated fixture filters and a private copy of the cached
media they can show, and develops its stills (`frontispiece.png`,
`viewer.png`); `--film DIR` also records `abv-showcase.mp4`. Both need the
witnessed build. A take and a running `abv` exclude each other through the
index's lock: close the viewer before a take and leave it closed until the take
ends.

For local release-candidate work:

```sh
scripts/check
cargo audit --deny warnings
scripts/verify-install
scripts/test-gui
scripts/test-wayland
foundry package
```

the pinned Eternalist Foundry workflow proves every declared host, builds and
tests the unsigned DMG and NSIS installer, and publishes artifacts only after
judging the complete evidence graph and finding the exact crate version on
crates.io.

anyway, see how wet it is on its
[portfolio page](https://eternalist.moe/projects/adequate-booru-viewer/).

### halp it's missing feature XYZ

tell your fable to make a good pr and I'll tell mine to consider it

no promises
