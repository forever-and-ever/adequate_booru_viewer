//! The loupe: the open image magnified past its fit, up to one screen pixel
//! per pixel of the original. The fit texture is too coarse for that and the
//! original too large for one texture, so the view is laid with shards:
//! squares of the original, cut from the coarsest halving that still
//! out-resolves the screen and uploaded only where the view looks.

use std::ops::Range;

use super::{viewer::VIEWER_FIT_MARGIN, *};

/// Scale gained per point of wheel scroll: a mouse notch multiplies by 1.22.
const LOUPE_RATE: f32 = 0.005;
/// Texels along a shard's edge, its skirt excluded.
const SHARD: usize = 512;
/// What one frame may spend cutting shards.
const CUT_BUDGET: Duration = Duration::from_millis(3);

/// A view of the open image above its fit. The viewer holds none at fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Loupe {
    /// Screen pixels per raster pixel: above the fit's, at most one.
    scale: f32,
    /// The image point at the view's center, each axis in `0.0..=1.0`.
    focus: egui::Vec2,
}

impl Loupe {
    pub(super) fn scale(self) -> f32 {
        self.scale
    }
}

/// Where the open image may stand on this frame's screen.
#[derive(Clone, Copy)]
pub(super) struct Easel {
    /// The largest view the screen affords, in points.
    bounds: egui::Vec2,
    /// The image at fit, in points.
    fit: egui::Vec2,
    /// Screen pixels per pixel of the original at fit.
    grain: f32,
    /// The scale a loupe lives strictly above: the grain once the original
    /// is at hand to cut, out of reach until then. An image the fit already
    /// shows pixel for pixel admits none.
    floor: f32,
}

impl Easel {
    pub(super) fn new(
        post: &PostRecord,
        texture: Option<&TextureHandle>,
        raster: Option<&RgbaBlade>,
        screen: egui::Vec2,
        reserved_width: f32,
        pixels_per_point: f32,
    ) -> Self {
        let bounds = egui::vec2(
            (screen.x - VIEWER_FIT_MARGIN * 2.0 - reserved_width).max(64.0),
            (screen.y - VIEWER_FIT_MARGIN * 2.0 - VIEWER_CHROME).max(64.0),
        );
        let native = stable_image_size(post, texture);
        let fit = contain_native(native, bounds);
        let width = raster.map_or(native.x, |blade| blade.size[0] as f32);
        let grain = fit.x * pixels_per_point / width;
        Self {
            bounds,
            fit,
            grain,
            floor: if raster.is_some() { grain } else { 1.0 },
        }
    }

    /// Screen pixels per pixel of the original under `loupe`.
    pub(super) fn scale(&self, loupe: Option<Loupe>) -> f32 {
        loupe.map_or(self.grain, Loupe::scale)
    }

    /// The whole image's size in points.
    fn size(&self, loupe: Option<Loupe>) -> egui::Vec2 {
        loupe.map_or(self.fit, |loupe| self.fit * (loupe.scale / self.floor))
    }

    /// The view: the image, cropped to what the screen affords.
    pub(super) fn view(&self, loupe: Option<Loupe>) -> egui::Vec2 {
        self.size(loupe).min(self.bounds)
    }

    /// `loupe` held to this geometry: at most one screen pixel per raster
    /// pixel, the fit once it falls to the floor, and never a view past the
    /// image's edge. An axis the view does not fill stays centered.
    pub(super) fn settle(&self, loupe: Option<Loupe>) -> Option<Loupe> {
        let loupe = loupe?;
        let scale = loupe.scale.min(1.0);
        if scale <= self.floor {
            return None;
        }
        let loupe = Loupe { scale, ..loupe };
        let reach = self.view(Some(loupe)) / self.size(Some(loupe)) * 0.5;
        Some(Loupe {
            focus: loupe.focus.clamp(reach, egui::Vec2::splat(1.0) - reach),
            ..loupe
        })
    }

    /// `loupe` scaled by `factor` about `anchor`, a point of the view
    /// measured from its center. The image point there stays put unless
    /// holding it would bring an edge of the image into the view.
    pub(super) fn zoomed(
        &self,
        loupe: Option<Loupe>,
        factor: f32,
        anchor: egui::Vec2,
    ) -> Option<Loupe> {
        if self.floor >= 1.0 {
            return None;
        }
        let from = loupe.unwrap_or(Loupe {
            scale: self.floor,
            focus: egui::Vec2::splat(0.5),
        });
        let to = Loupe {
            scale: (from.scale * factor).clamp(self.floor, 1.0),
            ..from
        };
        let point = from.focus + anchor / self.size(Some(from));
        self.settle(Some(Loupe {
            focus: point - anchor / self.size(Some(to)),
            ..to
        }))
    }

    /// `loupe` after the hand drags the image by `drag` points.
    pub(super) fn panned(&self, loupe: Loupe, drag: egui::Vec2) -> Option<Loupe> {
        self.settle(Some(Loupe {
            focus: loupe.focus - drag / self.size(Some(loupe)),
            ..loupe
        }))
    }

    /// Where the whole image lies when `view` shows it. A loupe's image
    /// starts on a whole screen pixel, so one pixel per pixel stays exact.
    pub(super) fn image(
        &self,
        view: egui::Rect,
        loupe: Option<Loupe>,
        pixels_per_point: f32,
    ) -> egui::Rect {
        let Some(loupe) = loupe else {
            return view;
        };
        let size = self.size(Some(loupe));
        let min = (view.center() - loupe.focus * size).to_vec2() * pixels_per_point;
        egui::Rect::from_min_size((min.round() / pixels_per_point).to_pos2(), size)
    }
}

/// One square of the raster halved `level` times.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Shard {
    level: u32,
    x: usize,
    y: usize,
}

impl Shard {
    /// The texels shard `index` shows along an axis of `edge` texels, then
    /// those its texture holds: a skirt of one neighboring texel keeps
    /// bilinear sampling continuous across shards.
    fn spans(index: usize, edge: usize) -> (Range<usize>, Range<usize>) {
        let core = index * SHARD..((index + 1) * SHARD).min(edge);
        let skirt = core.start.saturating_sub(1)..(core.end + 1).min(edge);
        (core, skirt)
    }
}

/// The open image's cut shards, each with the frame that last showed it.
#[derive(Default)]
pub(super) struct Shards {
    held: HashMap<Shard, (TextureHandle, u64)>,
    clock: u64,
}

impl Shards {
    /// Paints the raster at `image` through `painter`'s clip, `scale` screen
    /// pixels to the raster pixel. `base`, the fit texture, stands in for
    /// each shard not yet cut; returns whether any remain.
    pub(super) fn paint(
        &mut self,
        painter: &egui::Painter,
        blade: &RgbaBlade,
        base: egui::TextureId,
        image: egui::Rect,
        scale: f32,
        tint: egui::Color32,
    ) -> bool {
        let seen = painter.clip_rect().intersect(image);
        if !seen.is_positive() {
            return false;
        }
        let painter = painter.with_clip_rect(seen);
        self.clock += 1;
        let clock = self.clock;
        let level = scale.recip().log2().floor().max(0.0) as u32;
        let [width, height] = blade.level_size(level);
        // A texel spans a whole block of raster pixels even where the far
        // edge leaves its block partial; the clip trims the overhang.
        let raster = egui::vec2(blade.size[0] as f32, blade.size[1] as f32);
        let texel = image.size() / raster * (1_u32 << level) as f32;
        let first = ((seen.min - image.min) / texel).floor();
        let last = ((seen.max - image.min) / texel).ceil();
        let across = |first: f32, last: f32, edge: usize| {
            (first as usize).min(edge - 1) / SHARD..=((last as usize).clamp(1, edge) - 1) / SHARD
        };
        let columns = across(first.x, last.x, width);
        let shards: Vec<_> = across(first.y, last.y, height)
            .flat_map(|y| columns.clone().map(move |x| Shard { level, x, y }))
            .collect();
        let place = |shard: Shard| {
            let (across, _) = Shard::spans(shard.x, width);
            let (down, _) = Shard::spans(shard.y, height);
            egui::Rect::from_min_max(
                image.min + egui::vec2(across.start as f32, down.start as f32) * texel,
                image.min + egui::vec2(across.end as f32, down.end as f32) * texel,
            )
        };

        let aim = painter
            .ctx()
            .pointer_latest_pos()
            .unwrap_or_else(|| seen.center());
        let mut uncut: Vec<_> = shards
            .iter()
            .copied()
            .filter(|shard| !self.held.contains_key(shard))
            .collect();
        uncut.sort_by(|a, b| {
            place(*a)
                .distance_sq_to_pos(aim)
                .total_cmp(&place(*b).distance_sq_to_pos(aim))
        });
        let started = Instant::now();
        let mut cut = 0;
        for shard in &uncut {
            if cut > 0 && started.elapsed() >= CUT_BUDGET {
                break;
            }
            let (_, across) = Shard::spans(shard.x, width);
            let (_, down) = Shard::spans(shard.y, height);
            let texels = ColorImage::from_rgba_premultiplied(
                [across.len(), down.len()],
                &blade.reduce(level, across, down),
            );
            let texture = painter.ctx().load_texture(
                format!("shard-{}-{level}-{}-{}", blade.id, shard.x, shard.y),
                texels,
                TextureOptions::LINEAR,
            );
            let _new = self.held.insert(*shard, (texture, clock));
            cut += 1;
        }

        for shard in &shards {
            let place = place(*shard);
            let mut mesh = egui::Mesh::default();
            if let Some((texture, stamp)) = self.held.get_mut(shard) {
                *stamp = clock;
                let uv = |index: usize, edge: usize| {
                    let (core, skirt) = Shard::spans(index, edge);
                    let texels = skirt.len() as f32;
                    egui::Rangef::new(
                        (core.start - skirt.start) as f32 / texels,
                        (core.end - skirt.start) as f32 / texels,
                    )
                };
                mesh.texture_id = texture.id();
                mesh.add_rect_with_uv(
                    place,
                    egui::Rect::from_x_y_ranges(uv(shard.x, width), uv(shard.y, height)),
                    tint,
                );
            } else {
                mesh.texture_id = base;
                mesh.add_rect_with_uv(
                    place,
                    egui::Rect::from_min_max(
                        ((place.min - image.min) / image.size()).to_pos2(),
                        ((place.max - image.min) / image.size()).to_pos2(),
                    ),
                    tint,
                );
            }
            let _shard = painter.add(mesh);
        }

        // Keep a view's worth beyond the view itself, so a pan or a step
        // back across a level finds its shards cut.
        while self.held.len() > shards.len() * 2 {
            let Some(stalest) = self
                .held
                .iter()
                .filter(|(_, (_, stamp))| *stamp != clock)
                .min_by_key(|(_, (_, stamp))| *stamp)
                .map(|(shard, _)| *shard)
            else {
                break;
            };
            let _stale = self.held.remove(&stalest);
        }
        cut < uncut.len()
    }
}

/// Claims the frame's unmodified wheel scroll, in points.
fn take_scroll(ctx: &egui::Context) -> f32 {
    ctx.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y))
}

impl Bayonet {
    /// Installs `loupe`; the fit frees the shards a loupe cut.
    pub(super) fn set_loupe(&mut self, loupe: Option<Loupe>) {
        if loupe.is_none() {
            self.viewer_shards = Shards::default();
        }
        // The witness pairs the loupe with the frame painted under it.
        #[cfg(feature = "egui-test")]
        if loupe != self.viewer_loupe {
            self.viewer_painted = false;
        }
        self.viewer_loupe = loupe;
    }

    /// Steers the loupe from the image's `response`: the wheel or a pinch
    /// scales about the pointer, a drag pans, and a double-click trades the
    /// fit for one pixel per pixel and back.
    pub(super) fn steer_loupe(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        easel: &Easel,
    ) {
        let loupe = self.viewer_loupe;
        let anchor = ctx
            .pointer_latest_pos()
            .map_or(egui::Vec2::ZERO, |pointer| pointer - response.rect.center());
        let steered = if response.double_clicked_by(egui::PointerButton::Primary) {
            match loupe {
                Some(_) => None,
                None => easel.zoomed(None, f32::INFINITY, anchor),
            }
        } else {
            let factor = if response.contains_pointer() {
                (take_scroll(ctx) * LOUPE_RATE).exp() * ctx.input(egui::InputState::zoom_delta)
            } else {
                1.0
            };
            let zoomed = if factor == 1.0 {
                loupe
            } else {
                easel.zoomed(loupe, factor, anchor)
            };
            // The pointer's own travel, not the response's drag delta: that
            // one omits what a drag covered before it stopped being a click
            // and what it covered on the frame of its release, and the image
            // would trail the pointer by both.
            let primary = egui::PointerButton::Primary;
            let held = response.dragged_by(primary);
            let haul = if held && response.drag_started() {
                ctx.input(|input| input.pointer.total_drag_delta())
            } else if held || response.drag_stopped_by(primary) {
                Some(ctx.input(|input| input.pointer.delta()))
            } else {
                None
            };
            match (zoomed, haul) {
                (Some(loupe), Some(haul)) => easel.panned(loupe, haul),
                (zoomed, _) => zoomed,
            }
        };
        if steered.is_some() && response.contains_pointer() {
            ctx.set_cursor_icon(if response.dragged() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            });
        }
        if steered != loupe {
            self.set_loupe(steered);
            ctx.request_repaint();
        }
    }
}
