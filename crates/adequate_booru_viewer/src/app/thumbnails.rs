//! Thumbnail ownership follows the current paint, not the search horizon.
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use egui::{Context, TextureHandle};

use super::{ThumbLoad, blade_texture};
use crate::{
    media::RgbaBlade,
    model::{PostId, PostRecord},
    worker::Thumbnail,
};

const BYTES: usize = 128 * 1024 * 1024;
const REUSE: usize = 24;

#[derive(Clone, Copy, Eq, PartialEq)]
enum State {
    Loading,
    Ready,
    Failed,
}

struct Tile {
    order: Arc<Thumbnail>,
    state: State,
    picture: Option<(Arc<str>, TextureHandle)>,
    seen: u64,
    painted: u64,
}

struct Demand {
    order: Thumbnail,
    visible: bool,
    position: usize,
}

#[derive(Default)]
pub(super) struct Thumbnails {
    tiles: HashMap<PostId, Tile>,
    demand: HashMap<PostId, Demand>,
    pass: u64,
    discard_cold: bool,
}

impl Thumbnails {
    pub(super) fn reset(&mut self) {
        self.demand.clear();
        self.tiles.retain(|_, tile| tile.state == State::Ready);
        self.discard_cold = true;
    }

    pub(super) fn holds(&self, id: PostId) -> bool {
        self.tiles.contains_key(&id)
    }

    /// A family tile can need the same post as the grid at a different scale.
    pub(super) fn request(
        &mut self,
        post: &PostRecord,
        edge: f32,
        visible: bool,
    ) -> Option<ThumbLoad> {
        let (side, url) = post.thumbnail(edge)?;
        let id = post.id;
        let old = self.tiles.get(&id);
        let position = self.demand.len();
        let want = self.demand.entry(id).or_insert_with(|| Demand {
            order: Thumbnail {
                id,
                side,
                url: old
                    .filter(|tile| tile.order.url.as_ref() == url)
                    .map_or_else(|| Arc::from(url), |tile| Arc::clone(&tile.order.url)),
            },
            visible,
            position,
        });
        if (visible, side) > (want.visible, want.order.side) {
            want.visible = visible;
            want.order.side = side;
            want.order.url = Arc::from(url);
        }
        let Some(tile) = old else {
            return Some(ThumbLoad::Loading);
        };
        if let Some((source, picture)) = &tile.picture
            && (source.as_ref() == url
                || post
                    .media_urls()
                    .any(|candidate| candidate == source.as_ref()))
        {
            return Some(ThumbLoad::Ready(picture.clone()));
        }
        Some(
            if tile.state == State::Failed && tile.order.url.as_ref() == url {
                ThumbLoad::Fault
            } else {
                ThumbLoad::Loading
            },
        )
    }

    /// Reserve unfinished work at its worst-case RGBA size. If the visible
    /// set alone exceeds the budget, buy smaller rasters rather than holes.
    pub(super) fn plan(&mut self) -> Vec<Weak<Thumbnail>> {
        self.pass += 1;
        let mut wants = self
            .demand
            .drain()
            .map(|(_, demand)| demand)
            .collect::<Vec<_>>();
        wants.sort_unstable_by_key(|want| (!want.visible, want.position));
        let visible = wants.partition_point(|want| want.visible);
        let front = &mut wants[..visible];
        // Stick to the same buckets as the grid: adding a partial row
        // must not request a slightly different raster for every tile.
        let mut ceiling = 720;
        let mut spare = loop {
            if let Some(room) = front
                .iter()
                .try_fold(BYTES, |room, want| room.checked_sub(want.order.bytes()))
            {
                break room;
            }
            ceiling /= 2;
            for want in &mut *front {
                want.order.side = want.order.side.min(ceiling);
            }
        };
        let mut commands = Vec::new();
        for demand in wants {
            let order = demand.order;
            let cost = order.bytes();
            if !demand.visible {
                if cost > spare {
                    continue;
                }
                spare -= cost;
            }
            let tile = self.tiles.entry(order.id).or_insert_with(|| Tile {
                order: Arc::new(order.clone()),
                state: State::Loading,
                picture: None,
                seen: 0,
                painted: 0,
            });
            if *tile.order != order {
                tile.order = Arc::new(order);
                tile.state = State::Loading;
                tile.seen = 0;
            }
            if tile.seen == 0 {
                commands.push(Arc::downgrade(&tile.order));
            }
            tile.seen = self.pass;
            if demand.visible {
                tile.painted = self.pass;
            }
            // Keep one fallback while a sharper (or smaller) tier arrives.
            if tile.state != State::Ready
                && let Some((_, picture)) = &tile.picture
            {
                let extra = picture.byte_size().saturating_sub(cost);
                if extra <= spare {
                    spare -= extra;
                } else {
                    tile.picture = None;
                }
            }
        }

        // Unseen requests lose their last strong reference, even if queued
        // or already decoding. Only completed pictures can occupy the margin.
        let mut cold = self
            .tiles
            .iter()
            .filter(|(_, tile)| tile.seen != self.pass)
            // On reversal, protect the rows we actually showed before
            // speculative reads from the opposite direction.
            .map(|(&id, tile)| (tile.painted, tile.seen, id))
            .collect::<Vec<_>>();
        cold.sort_unstable_by(|a, b| b.cmp(a));
        let mut room = if self.discard_cold { 0 } else { REUSE };
        self.discard_cold = false;
        for (_, _, id) in cold {
            let tile = &self.tiles[&id];
            if room > 0 && tile.state == State::Ready && tile.order.bytes() <= spare {
                spare -= tile.order.bytes();
                room -= 1;
            } else {
                let _evicted = self.tiles.remove(&id);
            }
        }
        commands
    }

    pub(super) fn retry(&mut self, order: &Weak<Thumbnail>) {
        if let Some(order) = order.upgrade() {
            let _unqueued = self.tiles.remove(&order.id);
        }
    }

    pub(super) fn settle(
        &mut self,
        ctx: &Context,
        order: &Weak<Thumbnail>,
        result: Result<RgbaBlade, String>,
    ) -> Option<String> {
        let order = order.upgrade()?;
        let tile = self.tiles.get_mut(&order.id)?;
        if !Arc::ptr_eq(&order, &tile.order) {
            return None;
        }
        match result {
            Ok(blade) => {
                tile.picture = Some((Arc::clone(&order.url), blade_texture(ctx, &blade, "thumb")));
                tile.state = State::Ready;
                None
            }
            Err(fault) => {
                tile.state = State::Failed;
                Some(fault)
            }
        }
    }
}
