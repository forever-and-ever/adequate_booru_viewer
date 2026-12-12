use anyhow::{Context as _, Result, bail};
use image::{ImageBuffer, ImageReader, Rgba, imageops::FilterType};
use std::{
    io::{Cursor, Read as _, Write as _},
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};
use ureq::Agent;

use crate::model::{PostId, media_extension};

const MAX_MEDIA_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RgbaBlade {
    pub id: PostId,
    pub size: [usize; 2],
    pub rgba: Vec<u8>,
}

impl RgbaBlade {
    /// Forge a display-sized derivative with a proper reconstruction filter.
    /// GPU bilinear sampling alone aliases when an original is many times
    /// larger than its viewport.
    pub fn downsample(&self, bounds: [u32; 2]) -> Option<Self> {
        let width = u32::try_from(self.size[0]).ok()?;
        let height = u32::try_from(self.size[1]).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let scale = (f64::from(bounds[0].max(1)) / f64::from(width))
            .min(f64::from(bounds[1].max(1)) / f64::from(height))
            .min(1.0);
        if scale >= 1.0 {
            return None;
        }
        let target_width = (f64::from(width) * scale).round().max(1.0) as u32;
        let target_height = (f64::from(height) * scale).round().max(1.0) as u32;
        let source = ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, self.rgba.as_slice())?;
        let derivative =
            image::imageops::resize(&source, target_width, target_height, FilterType::Lanczos3);
        Some(Self {
            id: self.id,
            size: [target_width as usize, target_height as usize],
            rgba: derivative.into_raw(),
        })
    }

    /// The raster's size after `level` halvings; a partial block at a far
    /// edge still makes a texel.
    pub fn level_size(&self, level: u32) -> [usize; 2] {
        self.size.map(|edge| edge.div_ceil(1 << level))
    }

    /// Premultiplied RGBA for texels `x` by `y` of the raster halved `level`
    /// times. A texel is the mean of the pixels its block holds, so a partial
    /// block weighs only what exists. Both spans must lie within
    /// [`Self::level_size`].
    pub fn reduce(&self, level: u32, x: Range<usize>, y: Range<usize>) -> Vec<u8> {
        let [width, height] = self.size;
        let block = 1_usize << level;
        let mut texels = Vec::with_capacity(x.len() * y.len() * 4);
        let mut sums = vec![[0_u64; 4]; x.len()];
        for ty in y {
            sums.fill([0; 4]);
            let rows = ty * block..((ty + 1) * block).min(height);
            for sy in rows.clone() {
                let row = &self.rgba[sy * width * 4..(sy + 1) * width * 4];
                for (sum, tx) in sums.iter_mut().zip(x.clone()) {
                    let columns = tx * block..((tx + 1) * block).min(width);
                    for pixel in row[columns.start * 4..columns.end * 4].as_chunks::<4>().0 {
                        let alpha = u64::from(pixel[3]);
                        for (channel, value) in sum.iter_mut().zip(&pixel[..3]) {
                            *channel += u64::from(*value) * alpha;
                        }
                        sum[3] += alpha;
                    }
                }
            }
            for (sum, tx) in sums.iter().zip(x.clone()) {
                let pixels = (rows.len() * (((tx + 1) * block).min(width) - tx * block)) as u64;
                let color = pixels * 255;
                texels.extend([
                    ((sum[0] + color / 2) / color) as u8,
                    ((sum[1] + color / 2) / color) as u8,
                    ((sum[2] + color / 2) / color) as u8,
                    ((sum[3] + pixels / 2) / pixels) as u8,
                ]);
            }
        }
        texels
    }
}

#[derive(Clone)]
pub struct MediaCache {
    root: PathBuf,
    agent: Agent,
}

impl MediaCache {
    pub fn new(root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)
            .with_context(|| format!("create media cache {}", root.display()))?;
        // One pooled connection per fetcher (plus one spare), held long
        // enough to survive human browsing pauses without a re-handshake.
        let config = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .max_idle_connections_per_host(4)
            .max_idle_age(Duration::from_secs(90))
            .user_agent("adequate_booru_viewer/0.1 anonymous-readonly")
            .build();
        Ok(Self {
            root,
            agent: config.into(),
        })
    }

    pub fn blade(&self, id: PostId, url: &str) -> Result<RgbaBlade> {
        let bytes = self.bytes(id, url)?;
        decode(id, &bytes)
    }

    pub fn bytes(&self, id: PostId, url: &str) -> Result<Vec<u8>> {
        let path = cache_path(&self.root, id, url);
        let mut reader = std::fs::File::options();
        let _ = reader.read(true);
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt as _;

            let _ = reader.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

            let _ = reader.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        match reader.open(&path) {
            Ok(file) => {
                return read_media(file).with_context(|| format!("read {}", path.display()));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("open {}", path.display())),
        }

        let bytes = self.fetch(url)?;
        if bytes.is_empty() {
            bail!("empty media body");
        }
        // Each fetch owns its stage, even across processes. Only the rename
        // publishes bytes; losing an unsynced cache entry is harmless.
        let mut draft = tempfile::NamedTempFile::new_in(&self.root)
            .with_context(|| format!("stage {}", path.display()))?;
        draft
            .write_all(&bytes)
            .with_context(|| format!("write {}", path.display()))?;
        let _installed = draft
            .persist(&path)
            .with_context(|| format!("install {}", path.display()))?;
        Ok(bytes)
    }

    fn fetch(&self, url: &str) -> Result<Vec<u8>> {
        let mut response = self
            .agent
            .get(url)
            .call()
            .with_context(|| format!("GET media {url}"))?;
        response
            .body_mut()
            .with_config()
            .limit(MAX_MEDIA_BYTES)
            .read_to_vec()
            .context("read media body")
    }
}

fn usable(info: &std::fs::Metadata) -> bool {
    info.is_file() && (1..=MAX_MEDIA_BYTES).contains(&info.len())
}

fn read_media(file: std::fs::File) -> Result<Vec<u8>> {
    let info = file.metadata()?;
    if !usable(&info) {
        bail!("expected a nonempty media file up to {MAX_MEDIA_BYTES} bytes");
    }
    let mut bytes = Vec::with_capacity(info.len() as usize + 1);
    // A concurrently growing entry cannot lift the network body limit.
    let read = file.take(info.len() + 1).read_to_end(&mut bytes)?;
    if read as u64 != info.len() {
        bail!("media file changed during read");
    }
    Ok(bytes)
}

pub fn cached(root: &Path, id: PostId, url: &str) -> bool {
    cache_path(root, id, url)
        .symlink_metadata()
        .is_ok_and(|info| usable(&info))
}

pub fn cache_path(root: &Path, id: PostId, url: &str) -> PathBuf {
    root.join(cache_filename(id.0, url))
}

/// Cache leaf for one post and media variant.
pub fn cache_filename(id: u32, url: &str) -> String {
    format!("{id}-{:016x}.{}", fnv1a(url), extension(url))
}

fn decode(id: PostId, bytes: &[u8]) -> Result<RgbaBlade> {
    // JPEG is the bulk of booru bytes; zune-jpeg decodes it several times
    // faster than the image crate, in pure Rust on every platform. Anything
    // else (or a JPEG zune rejects) falls through to the image crate.
    if bytes.starts_with(&[0xFF, 0xD8])
        && let Some(blade) = decode_jpeg_fast(id, bytes)
    {
        return Ok(blade);
    }
    let image = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("guess media format")?
        .decode()
        .context("decode media")?
        .to_rgba8();
    let (w, h) = image.dimensions();
    Ok(RgbaBlade {
        id,
        size: [w as usize, h as usize],
        rgba: image.into_raw(),
    })
}

fn decode_jpeg_fast(id: PostId, bytes: &[u8]) -> Option<RgbaBlade> {
    let options = zune_core::options::DecoderOptions::default()
        .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options);
    let rgba = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    (rgba.len() == width * height * 4).then_some(RgbaBlade {
        id,
        size: [width, height],
        rgba,
    })
}

pub fn extension(url: &str) -> &str {
    media_extension(url).unwrap_or("img")
}

fn fnv1a(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn required_url(url: Option<&str>) -> Result<&str> {
    let Some(url) = url else {
        bail!("post has no media URL");
    };
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The loupe cuts shards span by span from every halving, partial blocks
    /// at the far edges included. A flat raster must stay flat at each level,
    /// and a span cut alone must match its place in the whole level: a slip
    /// in the block arithmetic panics the UI thread or seams the image.
    #[test]
    fn reduced_spans_agree_with_their_level() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut roll = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for case in 0..300 {
            let size = [1 + roll(37), 1 + roll(37)];
            let mut rgba: Vec<u8> = (0..4).map(|_| roll(256) as u8).collect();
            let flat = case % 2 == 0;
            for at in 4..size[0] * size[1] * 4 {
                rgba.push(if flat { rgba[at - 4] } else { roll(256) as u8 });
            }
            let blade = RgbaBlade {
                id: PostId(1),
                size,
                rgba,
            };
            let level = roll(4) as u32;
            let [width, height] = blade.level_size(level);
            let whole = blade.reduce(level, 0..width, 0..height);
            assert_eq!(whole.len(), width * height * 4);
            if flat {
                let tone = blade.reduce(0, 0..1, 0..1);
                assert!(
                    whole
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|texel| texel[..] == tone)
                );
            }
            let left = roll(width);
            let top = roll(height);
            let x = left..left + 1 + roll(width - left);
            let y = top..top + 1 + roll(height - top);
            let part = blade.reduce(level, x.clone(), y.clone());
            for (row, ty) in y.enumerate() {
                assert_eq!(
                    part[row * x.len() * 4..][..x.len() * 4],
                    whole[(ty * width + x.start) * 4..][..x.len() * 4],
                );
            }
        }
    }
}
