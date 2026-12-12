use anyhow::{Context as _, Result};
#[cfg(test)]
use crossbeam_channel::unbounded;
use crossbeam_channel::{Receiver, RecvTimeoutError, SendTimeoutError, Sender, bounded};
use eternalist_apps::NativeWake;
use roaring::RoaringBitmap;
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use crate::{
    booru::{Booru as _, Danbooru, DanbooruAccount, TagDefinition},
    configuration::{DanbooruAccountConfig, MirrorPolicy},
    date::DateRange,
    index::{CacheStats, FactMergeBudget, Scribe, TagSuggestion, Tenure},
    kin::Backfill,
    media::{MediaCache, RgbaBlade, required_url},
    model::{
        Corpus, FamilyTree, GalleryTopology, PostId, PostRecord, Query, SearchHit, Sort, Tag,
        TagPattern, TagPatternMatch,
    },
};

const DANBOORU_READ_GAP: Duration = Duration::from_millis(150);
const DANBOORU_WRITE_GAP: Duration = Duration::from_secs(1);
const SUGGESTION_LIMIT: usize = 12;
const EVENT_CAPACITY: usize = 32;
const REFRESH_COMMAND_CAPACITY: usize = 64;
const WARM_COMMAND_CAPACITY: usize = 16;
const FAMILY_COMMAND_CAPACITY: usize = 4;
const DEFINITION_COMMAND_CAPACITY: usize = 16;
const ACCOUNT_COMMAND_CAPACITY: usize = 4;
const MEDIA_COMMAND_CAPACITY: usize = 512;
const MEDIA_PENDING_CAPACITY: usize = 512;
const MEDIA_FETCHERS: usize = 3;
const MEDIA_OFFER_PATIENCE: Duration = Duration::from_millis(50);
const CRAWL_GAP: Duration = Duration::ZERO;
const CRAWL_EMPTY_GAP: Duration = Duration::from_mins(1);
const CRAWL_FAULT_GAP: Duration = Duration::from_secs(5);
const MERGE_GAP: Duration = Duration::from_millis(250);
const MERGE_IDLE_GAP: Duration = Duration::from_secs(2);
const MAX_FAMILY_FETCHES: usize = 256;
const FAMILY_POST_BATCH: usize = 100;

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct BladeEpoch(u64);

impl BladeEpoch {
    pub const ROOT: Self = Self(0);

    pub fn advance(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Debug)]
pub enum Command {
    Warm {
        query: Query,
        sort: Sort,
        first_page: u32,
        pages: u32,
    },
    Refresh {
        serial: u64,
        query: Query,
        local_favorites: Arc<RoaringBitmap>,
        corpus: Corpus,
        sort: Sort,
        dates: DateRange,
        topology: GalleryTopology,
        limit: usize,
    },
    Stats {
        serial: u64,
    },
    Suggest {
        serial: u64,
        prefix: String,
    },
    ResolvePatterns {
        serial: u64,
        patterns: Vec<TagPattern>,
    },
    Family {
        serial: u64,
        id: PostId,
    },
    TagDefinition {
        serial: u64,
        tag: Tag,
    },
    AddPostTags {
        id: PostId,
        tags: Vec<Tag>,
    },
    Blade {
        epoch: BladeEpoch,
        id: PostId,
        bucket: u8,
        url: Option<String>,
    },
    CullBlades {
        epoch: BladeEpoch,
    },
    FullBlade {
        id: PostId,
        url: Option<String>,
        texture_bound: [u32; 2],
    },
    SaveMedia {
        id: PostId,
        url: Option<String>,
        path: PathBuf,
    },
    /// Re-absorb one post from upstream (heals records predating tag hints).
    Refetch {
        id: PostId,
    },
    /// Warm the disk media cache with a post's full image, fire-and-forget.
    Prefetch {
        id: PostId,
        url: Option<String>,
    },
}

#[derive(Debug)]
pub enum Event {
    Refreshed {
        serial: u64,
        hit: SearchHit,
    },
    RefreshFault {
        serial: u64,
        fault: String,
    },
    Stats {
        serial: u64,
        stats: CacheStats,
    },
    StatsFault {
        serial: u64,
        fault: String,
    },
    Suggested {
        serial: u64,
        hits: Vec<TagSuggestion>,
    },
    PatternsResolved {
        serial: u64,
        expansions: Vec<(TagPattern, Vec<TagPatternMatch>)>,
    },
    Warmed {
        query_key: String,
        sort: Sort,
        first_page: u32,
        pages: u32,
        posts: usize,
        exhausted: bool,
    },
    WarmFault {
        query_key: String,
        sort: Sort,
        first_page: u32,
        fault: String,
    },
    Crawled {
        posts: usize,
        before: Option<PostId>,
    },
    KinCrawled {
        posts: usize,
        before: Option<PostId>,
        complete: bool,
    },
    Family {
        serial: u64,
        tree: FamilyTree,
    },
    FamilyFault {
        serial: u64,
        fault: String,
    },
    TagDefinition {
        serial: u64,
        tag: Tag,
        result: std::result::Result<Option<TagDefinition>, String>,
    },
    TagDefinitionsCancelled(Vec<(u64, Tag)>),
    PostTagsEdited {
        id: PostId,
        post: Option<Box<PostRecord>>,
        result: std::result::Result<(), String>,
    },
    Refetched {
        post: Option<Box<PostRecord>>,
    },
    Blade {
        bucket: u8,
        blade: RgbaBlade,
    },
    BladeFault {
        id: PostId,
        bucket: u8,
        fault: String,
    },
    FullBlade {
        blade: RgbaBlade,
        display: Option<RgbaBlade>,
    },
    FullBladeFault {
        id: PostId,
        fault: String,
    },
    MediaSaved {
        id: PostId,
        path: PathBuf,
    },
    MediaSaveFault {
        id: PostId,
        fault: String,
    },
    FactsMerged {
        batches: usize,
        bytes: usize,
        groups: usize,
    },
    Fault(String),
}

/// A lane may hold an index handle during a local operation, never across
/// a network request, rate limit or idle wait. Closing revokes all future
/// acquisitions, including those of HTTP calls that outlive the join budget.
struct Shift {
    tenure: Tenure,
    mirror: MirrorPolicy,
    read_at: Instant,
    write_at: Instant,
}

#[derive(Clone, Copy)]
enum Turn {
    Backfill,
    Read,
    Write,
}

struct Lane {
    shift: Mutex<Option<Shift>>,
    changed: Condvar,
    tx: Sender<Event>,
    wake: NativeWake,
}

/// How long status-grade events may pool before a repaint shows them.
const MURMUR: Duration = Duration::from_millis(350);

impl Lane {
    fn shift(&self) -> MutexGuard<'_, Option<Shift>> {
        self.shift.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tenure(&self) -> Option<Tenure> {
        self.shift().as_ref().map(|shift| shift.tenure.clone())
    }

    fn scribe(&self) -> Result<Scribe> {
        let shift = self.shift();
        let live = shift.as_ref().context("index retired")?;
        live.tenure.scribe().cloned().context(SEALED)
    }

    fn set_mirror(&self, policy: MirrorPolicy) {
        if let Some(shift) = self.shift().as_mut() {
            shift.mirror = policy;
            self.changed.notify_all();
        }
    }

    fn await_flow(&self) -> bool {
        self.changed
            .wait_while(self.shift(), |state| {
                state.as_ref().is_some_and(|shift| !shift.mirror.active())
            })
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn rest(&self, gap: Duration) -> bool {
        self.changed
            .wait_timeout_while(self.shift(), gap, |shift| shift.is_some())
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .is_some()
    }

    fn turn(&self, turn: Turn) -> Result<()> {
        let mut state = self.shift();
        while let Some(shift) = state.as_mut() {
            // Policy can change while a crawler waits for the shared rate gate.
            if matches!(turn, Turn::Backfill) && !shift.mirror.active() {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let (next, gap) = match turn {
                Turn::Read | Turn::Backfill => (&mut shift.read_at, DANBOORU_READ_GAP),
                Turn::Write => (&mut shift.write_at, DANBOORU_WRITE_GAP),
            };
            let now = Instant::now();
            if *next <= now {
                *next = now + gap;
                return Ok(());
            }
            let rest = next.duration_since(now);
            state = self
                .changed
                .wait_timeout(state, rest)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        anyhow::bail!("index retired")
    }

    fn defer_reads(&self, delay: Duration) {
        if let Some(shift) = self.shift().as_mut() {
            shift.read_at = shift.read_at.max(Instant::now() + delay);
        }
    }

    fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            let _woken = self.wake.request_foreground_repaint();
        }
    }

    fn murmur(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            let _woken = self.wake.request_foreground_repaint_after(MURMUR);
        }
    }
}

struct Crew {
    lane: Arc<Lane>,
    jobs: Vec<(thread::JoinHandle<()>, Receiver<()>)>,
}

impl Crew {
    fn spawn(&mut self, job: impl FnOnce(&Lane) + Send + 'static) {
        let lane = self.lane.clone();
        let (running, done) = bounded(0);
        let handle = thread::spawn(move || {
            let _running = running;
            job(&lane);
        });
        self.jobs.push((handle, done));
    }
}

impl Drop for Crew {
    fn drop(&mut self) {
        let retired = self.lane.shift().take();
        self.lane.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(2);
        for (job, done) in self.jobs.drain(..) {
            // Disconnect also acknowledges a panic. One shared deadline bounds
            // shutdown even when every network slot is occupied.
            if matches!(
                done.recv_deadline(deadline),
                Err(RecvTimeoutError::Disconnected)
            ) {
                let _joined = job.join();
            }
        }
        drop(retired);
    }
}

pub struct Worker {
    refresh_tx: Sender<RefreshCommand>,
    family_tx: Sender<FamilyCommand>,
    definition_tx: Option<Sender<DefinitionCommand>>,
    media_tx: Sender<MediaCommand>,
    /// The lanes that absorb into the index; a sealed session spawns none.
    absorption: Option<Absorption>,
    rx: Receiver<Event>,
    // Last: disconnect all commands and release blocked event sends before joining.
    crew: Crew,
}

struct Absorption {
    warm_tx: Sender<WarmCommand>,
    account_tx: Option<Sender<AccountCommand>>,
}

const SEALED: &str = "the index is sealed read-only for this session";

impl Absorption {
    fn spawn(
        crew: &mut Crew,
        booru: Danbooru,
        account_config: Option<DanbooruAccountConfig>,
        config_dir: &Path,
    ) -> (Self, AccountReadiness) {
        let (warm_tx, warm_rx) = bounded(WARM_COMMAND_CAPACITY);
        let warmer = booru.clone();
        crew.spawn(move |lane| warm_loop(warmer, warm_rx, lane));
        let (account_tx, readiness) = match account_config {
            None => (None, AccountReadiness::Unconfigured),
            Some(config) => match DanbooruAccount::open(&config, config_dir) {
                Ok(account) => {
                    let (account_tx, account_rx) = bounded(ACCOUNT_COMMAND_CAPACITY);
                    crew.spawn(move |lane| account_loop(account, account_rx, lane));
                    (Some(account_tx), AccountReadiness::Ready)
                }
                Err(error) => (None, AccountReadiness::Unavailable(format!("{error:#}"))),
            },
        };
        let kin = booru.clone();
        crew.spawn(move |lane| kin_loop(kin, lane));
        crew.spawn(move |lane| crawl_loop(booru, lane));
        crew.spawn(merge_loop);
        (
            Self {
                warm_tx,
                account_tx,
            },
            readiness,
        )
    }
}

#[derive(Clone, Debug)]
pub enum AccountReadiness {
    Unconfigured,
    Ready,
    Unavailable(String),
}

impl AccountReadiness {
    pub fn push_denial(&self) -> Option<&str> {
        match self {
            Self::Unconfigured => Some("set up creds to push tags"),
            Self::Ready => None,
            Self::Unavailable(message) => Some(message),
        }
    }

    pub const fn is_unconfigured(&self) -> bool {
        matches!(self, Self::Unconfigured)
    }

    #[cfg(feature = "egui-test")]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready)
    }
}

impl Worker {
    pub fn spawn(
        tenure: Tenure,
        media: MediaCache,
        ctx: egui::Context,
        mirror_policy: MirrorPolicy,
        account_config: Option<DanbooruAccountConfig>,
        config_dir: PathBuf,
    ) -> (Self, AccountReadiness) {
        let (refresh_tx, refresh_rx) = bounded(REFRESH_COMMAND_CAPACITY);
        let (family_tx, family_rx) = bounded(FAMILY_COMMAND_CAPACITY);
        let (media_tx, media_rx) = bounded(MEDIA_COMMAND_CAPACITY);
        let (event_tx, event_rx) = bounded(EVENT_CAPACITY);
        let sealed = tenure.sealed();
        let now = Instant::now();
        let mut crew = Crew {
            lane: Arc::new(Lane {
                tx: event_tx,
                wake: NativeWake::from_context(&ctx),
                shift: Mutex::new(Some(Shift {
                    tenure,
                    mirror: mirror_policy,
                    read_at: now,
                    write_at: now,
                })),
                changed: Condvar::new(),
            }),
            jobs: Vec::new(),
        };
        crew.spawn(move |lane| refresh_loop(refresh_rx, lane));
        let booru = Danbooru::new();
        let family = booru.clone();
        crew.spawn(move |lane| family_loop(family, family_rx, lane));
        let definition_tx = booru.tag_definitions().map(|_| {
            let (definition_tx, definition_rx) = bounded(DEFINITION_COMMAND_CAPACITY);
            let definitions = booru.clone();
            crew.spawn(move |lane| definition_loop(definitions, definition_rx, lane));
            definition_tx
        });
        // One dispatcher keeps epoch culling and full-blade priority coherent.
        let (media_work_tx, media_work_rx) = bounded::<MediaCommand>(0);
        crew.spawn(move |lane| media_dispatch(media_rx, media_work_tx, lane));
        for _ in 0..MEDIA_FETCHERS {
            let cache = media.clone();
            let work = media_work_rx.clone();
            crew.spawn(move |lane| media_fetch_loop(cache, work, lane));
        }
        let (absorption, account_readiness) = if sealed {
            (
                None,
                account_config.map_or(AccountReadiness::Unconfigured, |_| {
                    AccountReadiness::Unavailable(SEALED.to_owned())
                }),
            )
        } else {
            let (absorption, readiness) =
                Absorption::spawn(&mut crew, booru, account_config, &config_dir);
            (Some(absorption), readiness)
        };
        (
            Self {
                refresh_tx,
                family_tx,
                definition_tx,
                media_tx,
                absorption,
                rx: event_rx,
                crew,
            },
            account_readiness,
        )
    }

    pub fn send(&self, command: Command) -> Result<()> {
        match command {
            Command::Refresh {
                serial,
                query,
                local_favorites,
                corpus,
                sort,
                dates,
                topology,
                limit,
            } => self
                .refresh_tx
                .try_send(RefreshCommand::Search {
                    serial,
                    query,
                    local_favorites,
                    corpus,
                    sort,
                    dates,
                    topology,
                    limit,
                })
                .context("send refresh worker command"),
            Command::Stats { serial } => self
                .refresh_tx
                .try_send(RefreshCommand::Stats { serial })
                .context("send stats worker command"),
            Command::Suggest { serial, prefix } => self
                .refresh_tx
                .try_send(RefreshCommand::Suggest { serial, prefix })
                .context("send suggest worker command"),
            Command::ResolvePatterns { serial, patterns } => self
                .refresh_tx
                .try_send(RefreshCommand::ResolvePatterns { serial, patterns })
                .context("send tag-pattern worker command"),
            Command::Family { serial, id } => self
                .family_tx
                .try_send(FamilyCommand { serial, id })
                .context("send family worker command"),
            Command::TagDefinition { serial, tag } => self
                .definition_tx
                .as_ref()
                .context("provider has no tag-definition source")?
                .try_send(DefinitionCommand { serial, tag })
                .context("send tag-definition worker command"),
            Command::AddPostTags { id, tags } => self
                .absorption
                .as_ref()
                .context(SEALED)?
                .account_tx
                .as_ref()
                .context("Danbooru account is not configured")?
                .try_send(AccountCommand::AddPostTags { id, tags })
                .context("send Danbooru tag edit"),
            Command::Warm {
                query,
                sort,
                first_page,
                pages,
            } => self
                .absorption
                .as_ref()
                .context(SEALED)?
                .warm_tx
                .try_send(WarmCommand::Warm {
                    query,
                    sort,
                    first_page,
                    pages,
                })
                .context("send warm worker command"),
            Command::Blade {
                epoch,
                id,
                bucket,
                url,
            } => self
                .media_tx
                .try_send(MediaCommand::Blade {
                    epoch,
                    id,
                    bucket,
                    url,
                })
                .context("send media worker command"),
            Command::CullBlades { epoch } => self
                .media_tx
                .try_send(MediaCommand::Cull { epoch })
                .context("send media worker command"),
            Command::FullBlade {
                id,
                url,
                texture_bound,
            } => self
                .media_tx
                .try_send(MediaCommand::FullBlade {
                    id,
                    url,
                    texture_bound,
                })
                .context("send media worker command"),
            Command::SaveMedia { id, url, path } => self
                .media_tx
                .try_send(MediaCommand::Save { id, url, path })
                .context("send media worker command"),
            Command::Refetch { id } => self
                .absorption
                .as_ref()
                .context(SEALED)?
                .warm_tx
                .try_send(WarmCommand::Refetch(id))
                .context("send refetch worker command"),
            Command::Prefetch { id, url } => self
                .media_tx
                .try_send(MediaCommand::Prefetch { id, url })
                .context("send prefetch worker command"),
        }
    }

    pub fn take_event(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    pub fn has_pending_events(&self) -> bool {
        !self.rx.is_empty()
    }

    pub fn has_tag_definitions(&self) -> bool {
        self.definition_tx.is_some()
    }

    pub fn set_mirror_policy(&self, policy: MirrorPolicy) {
        self.crew.lane.set_mirror(policy);
    }
}

#[derive(Debug)]
enum RefreshCommand {
    Search {
        serial: u64,
        query: Query,
        local_favorites: Arc<RoaringBitmap>,
        corpus: Corpus,
        sort: Sort,
        dates: DateRange,
        topology: GalleryTopology,
        limit: usize,
    },
    Stats {
        serial: u64,
    },
    Suggest {
        serial: u64,
        prefix: String,
    },
    ResolvePatterns {
        serial: u64,
        patterns: Vec<TagPattern>,
    },
}

#[derive(Clone, Copy, Debug)]
struct FamilyCommand {
    serial: u64,
    id: PostId,
}

#[derive(Debug)]
struct DefinitionCommand {
    serial: u64,
    tag: Tag,
}

#[derive(Debug)]
enum AccountCommand {
    AddPostTags { id: PostId, tags: Vec<Tag> },
}

#[derive(Debug)]
enum WarmCommand {
    Warm {
        query: Query,
        sort: Sort,
        first_page: u32,
        pages: u32,
    },
    Refetch(PostId),
}

#[derive(Debug)]
enum MediaCommand {
    Blade {
        epoch: BladeEpoch,
        id: PostId,
        bucket: u8,
        url: Option<String>,
    },
    Cull {
        epoch: BladeEpoch,
    },
    FullBlade {
        id: PostId,
        url: Option<String>,
        texture_bound: [u32; 2],
    },
    Save {
        id: PostId,
        url: Option<String>,
        path: PathBuf,
    },
    Prefetch {
        id: PostId,
        url: Option<String>,
    },
}

fn refresh_loop(commands: Receiver<RefreshCommand>, lane: &Lane) {
    while let Ok(first) = commands.recv() {
        let Some(index) = lane.tenure() else {
            return;
        };
        let mut search = None;
        let mut stats = None;
        let mut suggest = None;
        let mut patterns = None;
        collect_refresh(first, &mut search, &mut stats, &mut suggest, &mut patterns);
        for command in commands.try_iter() {
            collect_refresh(
                command,
                &mut search,
                &mut stats,
                &mut suggest,
                &mut patterns,
            );
        }
        if let Some((serial, prefix)) = suggest {
            let event = match index.tag_suggestions(&prefix, SUGGESTION_LIMIT) {
                Ok(hits) => Event::Suggested { serial, hits },
                Err(err) => Event::Fault(format!("{err:#}")),
            };
            lane.send(event);
        }
        if let Some((serial, patterns)) = patterns {
            let event = match index.tag_pattern_matches(&patterns) {
                Ok(expansions) => Event::PatternsResolved { serial, expansions },
                Err(err) => Event::Fault(format!("{err:#}")),
            };
            lane.send(event);
        }
        if let Some((serial, query, local_favorites, corpus, sort, dates, topology, limit)) = search
        {
            let event = match index.search_corpus(
                &query,
                &local_favorites,
                corpus,
                sort,
                dates,
                topology,
                limit,
            ) {
                Ok(hit) => Event::Refreshed { serial, hit },
                Err(err) => Event::RefreshFault {
                    serial,
                    fault: format!("{err:#}"),
                },
            };
            lane.send(event);
        }
        if let Some(serial) = stats {
            let event = match index.stats() {
                Ok(stats) => Event::Stats { serial, stats },
                Err(err) => Event::StatsFault {
                    serial,
                    fault: format!("{err:#}"),
                },
            };
            lane.send(event);
        }
    }
}

type PendingSearch = Option<(
    u64,
    Query,
    Arc<RoaringBitmap>,
    Corpus,
    Sort,
    DateRange,
    GalleryTopology,
    usize,
)>;

fn collect_refresh(
    command: RefreshCommand,
    search: &mut PendingSearch,
    stats: &mut Option<u64>,
    suggest: &mut Option<(u64, String)>,
    patterns: &mut Option<(u64, Vec<TagPattern>)>,
) {
    match command {
        RefreshCommand::Search {
            serial,
            query,
            local_favorites,
            corpus,
            sort,
            dates,
            topology,
            limit,
        } => {
            *search = Some((
                serial,
                query,
                local_favorites,
                corpus,
                sort,
                dates,
                topology,
                limit,
            ));
        }
        RefreshCommand::Stats { serial } => *stats = Some(serial),
        RefreshCommand::Suggest { serial, prefix } => *suggest = Some((serial, prefix)),
        RefreshCommand::ResolvePatterns {
            serial,
            patterns: demand,
        } => *patterns = Some((serial, demand)),
    }
}

fn family_loop(booru: Danbooru, commands: Receiver<FamilyCommand>, lane: &Lane) {
    while let Ok(mut command) = commands.recv() {
        for newer in commands.try_iter() {
            command = newer;
        }
        let Some(tenure) = lane.tenure() else {
            return;
        };
        match tenure.family_tree(command.id) {
            Ok(tree) => lane.send(Event::Family {
                serial: command.serial,
                tree,
            }),
            Err(err) => {
                lane.send(Event::FamilyFault {
                    serial: command.serial,
                    fault: format!("{err:#}"),
                });
                continue;
            }
        }
        if tenure.sealed() {
            continue;
        }
        drop(tenure);
        match hydrate_family(&booru, lane, command.id) {
            Ok(true) => match lane
                .scribe()
                .and_then(|scribe| scribe.family_tree(command.id))
            {
                Ok(tree) => lane.send(Event::Family {
                    serial: command.serial,
                    tree,
                }),
                Err(err) => lane.send(Event::FamilyFault {
                    serial: command.serial,
                    fault: format!("{err:#}"),
                }),
            },
            Ok(false) => {}
            Err(err) => lane.send(Event::FamilyFault {
                serial: command.serial,
                fault: format!("{err:#}"),
            }),
        }
    }
}

fn definition_loop(booru: Danbooru, commands: Receiver<DefinitionCommand>, lane: &Lane) {
    while let Ok(mut command) = commands.recv() {
        let mut cancelled = Vec::new();
        for newer in commands.try_iter() {
            cancelled.push((command.serial, command.tag));
            command = newer;
        }
        if !cancelled.is_empty() {
            lane.send(Event::TagDefinitionsCancelled(cancelled));
        }
        if lane.turn(Turn::Read).is_err() {
            return;
        }
        let result = booru
            .tag_definitions()
            .context("provider withdrew tag-definition capability")
            .map_err(|err| format!("{err:#}"))
            .and_then(|source| {
                source.tag_definition(&command.tag).map_err(|fault| {
                    if let Some(cooloff) = fault.cooloff {
                        lane.defer_reads(cooloff);
                    }
                    fault.message
                })
            });
        lane.send(Event::TagDefinition {
            serial: command.serial,
            tag: command.tag,
            result,
        });
    }
}

fn account_loop(account: DanbooruAccount, commands: Receiver<AccountCommand>, lane: &Lane) {
    while let Ok(command) = commands.recv() {
        match command {
            AccountCommand::AddPostTags { id, tags } => {
                if lane.turn(Turn::Write).is_err() {
                    return;
                }
                let (post, result) = match account.add_post_tags(id, &tags) {
                    Ok(harvest) => {
                        let (post, stored) = absorb_account_harvest(lane, &harvest);
                        let result =
                            stored.map_err(|err| format!("store edited post {id}: {err:#}"));
                        (Some(post), result)
                    }
                    Err(fault) => {
                        let mut message = fault.message;
                        let post = fault.harvest.as_deref().map(|harvest| {
                            let (post, stored) = absorb_account_harvest(lane, harvest);
                            if let Err(err) = stored {
                                let _written = write!(message, "; store reconciled post: {err:#}");
                            }
                            post
                        });
                        (post, Err(message))
                    }
                };
                lane.send(Event::PostTagsEdited { id, post, result });
            }
        }
    }
}

fn absorb_account_harvest(
    lane: &Lane,
    harvest: &crate::model::Harvest,
) -> (Box<PostRecord>, Result<()>) {
    let post = Box::new(harvest.post.clone());
    let stored = lane
        .scribe()
        .and_then(|scribe| scribe.absorb_harvest(std::slice::from_ref(harvest)));
    (post, stored)
}

fn hydrate_family(booru: &Danbooru, lane: &Lane, focus: PostId) -> Result<bool> {
    if lane.scribe()?.family_hydrated(focus)? {
        return Ok(false);
    }
    let mut facts = BTreeMap::new();
    let mut cursor = focus;
    let mut root = focus;
    for _ in 0..=4 {
        lane.turn(Turn::Read)?;
        let Some(fact) = booru.kin_single(cursor)? else {
            break;
        };
        root = fact.parent.unwrap_or(fact.id);
        let parent = fact.parent;
        let _old = facts.insert(fact.id, fact);
        let Some(parent) = parent else {
            root = cursor;
            break;
        };
        cursor = parent;
    }

    let mut queue = VecDeque::from([root]);
    let mut visited = HashSet::new();
    let mut fetches = 0;
    while let Some(parent) = queue.pop_front() {
        if !visited.insert(parent) {
            continue;
        }
        let may_have_children = facts.get(&parent).is_none_or(|fact| fact.has_children);
        if !may_have_children {
            continue;
        }
        if fetches == MAX_FAMILY_FETCHES {
            anyhow::bail!("family rooted at #{root} exceeds {MAX_FAMILY_FETCHES} fetches");
        }
        fetches += 1;
        lane.turn(Turn::Read)?;
        for child in booru.kin_children(parent)? {
            if child.has_children {
                queue.push_back(child.id);
            }
            let _old = facts.insert(child.id, child);
        }
    }
    if facts.is_empty() {
        anyhow::bail!("Danbooru returned no kin record for #{focus}");
    }
    let facts = facts.into_values().collect::<Vec<_>>();
    let missing = lane
        .scribe()?
        .missing_posts(facts.iter().map(|fact| fact.id))?;
    for ids in missing.chunks(FAMILY_POST_BATCH) {
        lane.turn(Turn::Read)?;
        let posts = booru.posts_by_ids(ids)?;
        lane.scribe()?.absorb_harvest(&posts)?;
    }
    lane.scribe()?.absorb_family(&facts, root)?;
    Ok(true)
}

fn warm_loop(booru: Danbooru, commands: Receiver<WarmCommand>, lane: &Lane) {
    for command in commands {
        let event = match command {
            WarmCommand::Warm {
                query,
                sort,
                first_page,
                pages,
            } => {
                let query_key = query.to_text();
                match warm(&booru, lane, query, sort, first_page, pages) {
                    Ok(event) => event,
                    Err(err) => Event::WarmFault {
                        query_key,
                        sort,
                        first_page,
                        fault: format!("{err:#}"),
                    },
                }
            }
            WarmCommand::Refetch(id) => match refetch(&booru, lane, id) {
                Ok(event) => event,
                Err(err) => Event::Fault(format!("{err:#}")),
            },
        };
        lane.send(event);
    }
}

fn media_dispatch(commands: Receiver<MediaCommand>, work: Sender<MediaCommand>, lane: &Lane) {
    let mut pending = VecDeque::new();
    let mut epoch = BladeEpoch::ROOT;
    while let Some(command) = next_media_command(&commands, &mut pending, &mut epoch) {
        if lane.shift().is_none() {
            return;
        }
        // The offer times out so a command waiting on a saturated pool returns
        // to the queue and stays subject to epoch culling and reprioritization.
        match work.send_timeout(command, MEDIA_OFFER_PATIENCE) {
            Ok(()) => {}
            Err(SendTimeoutError::Timeout(command)) => pending.push_front(command),
            Err(SendTimeoutError::Disconnected(_)) => return,
        }
    }
}

fn media_fetch_loop(media: MediaCache, work: Receiver<MediaCommand>, lane: &Lane) {
    for command in work {
        if lane.shift().is_none() {
            return;
        }
        let event = match command {
            MediaCommand::Blade {
                id, bucket, url, ..
            } => match required_url(url.as_deref()).and_then(|url| media.blade(id, url)) {
                Ok(blade) => Event::Blade { bucket, blade },
                Err(err) => Event::BladeFault {
                    id,
                    bucket,
                    fault: format!("{err:#}"),
                },
            },
            MediaCommand::Cull { .. } => continue,
            MediaCommand::FullBlade {
                id,
                url,
                texture_bound,
            } => match required_url(url.as_deref()).and_then(|url| media.blade(id, url)) {
                Ok(blade) => {
                    let display = blade.downsample(texture_bound);
                    Event::FullBlade { blade, display }
                }
                Err(err) => Event::FullBladeFault {
                    id,
                    fault: format!("{err:#}"),
                },
            },
            MediaCommand::Save { id, url, path } => {
                match required_url(url.as_deref()).and_then(|url| save_media(&media, id, url, path))
                {
                    Ok(path) => Event::MediaSaved { id, path },
                    Err(err) => Event::MediaSaveFault {
                        id,
                        fault: format!("{err:#}"),
                    },
                }
            }
            // Best-effort byte warm into the disk cache: no decode, no event.
            MediaCommand::Prefetch { id, url } => {
                let _warmed = required_url(url.as_deref()).and_then(|url| media.bytes(id, url));
                continue;
            }
        };
        lane.send(event);
    }
}

fn save_media(media: &MediaCache, id: PostId, url: &str, path: PathBuf) -> Result<PathBuf> {
    let bytes = media.bytes(id, url)?;
    std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

fn next_media_command(
    commands: &Receiver<MediaCommand>,
    pending: &mut VecDeque<MediaCommand>,
    epoch: &mut BladeEpoch,
) -> Option<MediaCommand> {
    loop {
        if pending.is_empty() {
            pending.push_back(commands.recv().ok()?);
        }
        pending.extend(
            commands
                .try_iter()
                .take(MEDIA_PENDING_CAPACITY.saturating_sub(pending.len())),
        );
        *epoch = pending
            .iter()
            .filter_map(MediaCommand::blade_epoch)
            .max()
            .unwrap_or(*epoch)
            .max(*epoch);
        pending.retain(|command| command.is_live(*epoch));
        let full = pending
            .iter()
            .position(|command| matches!(command, MediaCommand::FullBlade { .. }));
        let save = pending
            .iter()
            .position(|command| matches!(command, MediaCommand::Save { .. }));
        if let Some(command) = full
            .and_then(|slot| pending.remove(slot))
            .or_else(|| save.and_then(|slot| pending.remove(slot)))
            .or_else(|| pending.pop_front())
        {
            return Some(command);
        }
    }
}

impl MediaCommand {
    fn blade_epoch(&self) -> Option<BladeEpoch> {
        match self {
            Self::Blade { epoch, .. } => Some(*epoch),
            Self::Cull { epoch } => Some(*epoch),
            Self::FullBlade { .. } | Self::Save { .. } | Self::Prefetch { .. } => None,
        }
    }

    fn is_live(&self, epoch: BladeEpoch) -> bool {
        match self {
            Self::Blade {
                epoch: candidate, ..
            } => *candidate >= epoch,
            Self::Cull { .. } => false,
            Self::FullBlade { .. } | Self::Save { .. } | Self::Prefetch { .. } => true,
        }
    }
}

fn crawl_loop(booru: Danbooru, lane: &Lane) {
    while lane.await_flow() {
        let gap = match crawl_once(&booru, lane) {
            Ok(event @ Event::Crawled { posts, .. }) => {
                lane.murmur(event);
                if posts == 0 {
                    CRAWL_EMPTY_GAP
                } else {
                    CRAWL_GAP
                }
            }
            Ok(event) => {
                lane.murmur(event);
                CRAWL_GAP
            }
            Err(err) => {
                lane.murmur(Event::Fault(format!("{err:#}")));
                CRAWL_FAULT_GAP
            }
        };
        if !gap.is_zero() && !lane.rest(gap) {
            return;
        }
    }
}

fn merge_loop(lane: &Lane) {
    while let Ok(index) = lane.scribe() {
        let merged = index.merge_pending_facts(FactMergeBudget::STEADY);
        drop(index);
        let gap = match merged {
            Ok(merge) if merge.batches == 0 => MERGE_IDLE_GAP,
            Ok(merge) => {
                lane.murmur(Event::FactsMerged {
                    batches: merge.batches,
                    bytes: merge.bytes,
                    groups: merge.groups,
                });
                MERGE_GAP
            }
            Err(err) => {
                lane.murmur(Event::Fault(format!("{err:#}")));
                CRAWL_FAULT_GAP
            }
        };
        if !lane.rest(gap) {
            return;
        }
    }
}

fn warm(
    booru: &Danbooru,
    lane: &Lane,
    query: Query,
    sort: Sort,
    first_page: u32,
    pages: u32,
) -> Result<Event> {
    let mut absorbed = 0;
    let pages = pages.max(1);
    let mut fetched = 0;
    let mut exhausted = false;
    for offset in 0..pages {
        let page = first_page + offset;
        lane.turn(Turn::Read)?;
        let posts = booru.posts(&query, sort, page)?;
        fetched += 1;
        if posts.is_empty() {
            exhausted = true;
            break;
        }
        absorbed += posts.len();
        lane.scribe()?.absorb_harvest(&posts)?;
    }
    Ok(Event::Warmed {
        query_key: query.to_text(),
        sort,
        first_page,
        pages: fetched,
        posts: absorbed,
        exhausted,
    })
}

fn refetch(booru: &Danbooru, lane: &Lane, id: PostId) -> Result<Event> {
    lane.turn(Turn::Read)?;
    let posts = booru.single(id)?;
    lane.scribe()?.absorb_harvest(&posts)?;
    Ok(Event::Refetched {
        post: posts
            .into_iter()
            .next()
            .map(|harvest| Box::new(harvest.post)),
    })
}

fn crawl_once(booru: &Danbooru, lane: &Lane) -> Result<Event> {
    let before = lane.scribe()?.crawl_before()?;
    lane.turn(Turn::Backfill)?;
    let posts = booru.crawl_page(before)?;
    let next = posts.iter().map(|harvest| harvest.post.id).min();
    if !posts.is_empty() {
        lane.scribe()?.absorb_crawl_harvest(&posts, next)?;
    }
    Ok(Event::Crawled {
        posts: posts.len(),
        before: next,
    })
}

fn kin_loop(booru: Danbooru, lane: &Lane) {
    while lane.await_flow() {
        let gap = match kin_once(&booru, lane) {
            Ok(event @ Event::KinCrawled { complete, .. }) => {
                lane.murmur(event);
                if complete {
                    return;
                }
                CRAWL_GAP
            }
            Ok(event) => {
                lane.murmur(event);
                CRAWL_GAP
            }
            Err(err) => {
                lane.murmur(Event::Fault(format!("{err:#}")));
                CRAWL_FAULT_GAP
            }
        };
        if !gap.is_zero() && !lane.rest(gap) {
            return;
        }
    }
}

fn kin_once(booru: &Danbooru, lane: &Lane) -> Result<Event> {
    let Backfill::Running(before) = lane.scribe()?.kin_backfill()? else {
        return Ok(Event::KinCrawled {
            posts: 0,
            before: None,
            complete: true,
        });
    };
    lane.turn(Turn::Backfill)?;
    let facts = booru.kin_page(before)?;
    let next = facts.iter().map(|fact| fact.id).min();
    let complete = facts.is_empty();
    lane.scribe()?.absorb_kin_crawl(&facts, next, complete)?;
    Ok(Event::KinCrawled {
        posts: facts.len(),
        before: next,
        complete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Index;

    #[test]
    fn closing_a_paused_mirror_releases_a_clean_index() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("index.redb");
        let tenure = Tenure::Forged(Index::forge(&path)?);
        let (worker, _) = Worker::spawn(
            tenure,
            MediaCache::new(dir.path().join("media"))?,
            egui::Context::default(),
            MirrorPolicy::Paused,
            None,
            dir.path().to_owned(),
        );
        worker.send(Command::Stats { serial: 1 })?;
        let _reply = worker.rx.recv_timeout(Duration::from_secs(5))?;
        drop(worker);
        // A writable reopen would silently repair a session abandoned by a detached lane.
        let _reader = redb::ReadOnlyDatabase::open(path)?;
        Ok(())
    }

    #[test]
    fn media_queue_prioritizes_full_blades_and_culls_stale_epochs() -> Result<()> {
        let (tx, rx) = unbounded();
        let stale = BladeEpoch::ROOT.advance();
        let live = stale.advance();
        tx.send(MediaCommand::Blade {
            epoch: stale,
            id: PostId(1),
            bucket: 1,
            url: None,
        })
        .context("send stale blade")?;
        tx.send(MediaCommand::Cull { epoch: live })
            .context("send cull")?;
        tx.send(MediaCommand::Blade {
            epoch: live,
            id: PostId(2),
            bucket: 1,
            url: None,
        })
        .context("send live blade")?;
        tx.send(MediaCommand::FullBlade {
            id: PostId(9),
            url: None,
            texture_bound: [1920, 1080],
        })
        .context("send full blade")?;
        let mut pending = VecDeque::new();
        let mut epoch = BladeEpoch::ROOT;
        let command = next_media_command(&rx, &mut pending, &mut epoch).context("media command")?;
        let MediaCommand::FullBlade { id, .. } = command else {
            anyhow::bail!("expected full blade priority");
        };
        assert_eq!(id, PostId(9));

        let command = next_media_command(&rx, &mut pending, &mut epoch).context("media command")?;
        let MediaCommand::Blade { id, .. } = command else {
            anyhow::bail!("expected live blade after full blade");
        };
        assert_eq!(id, PostId(2));
        assert!(pending.is_empty(), "stale blade survived epoch culling");
        Ok(())
    }
}
