use anyhow::{Context as _, Result, bail};
use roaring::RoaringBitmap;
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::model::PostId;

const MAGIC: &[u8; 8] = b"ABVFAV01";

/// Durable user-owned post identity, independent of the disposable booru
/// index. Snapshots are `Arc`-cheap because every retrieval owns the exact
/// favorite universe against which it was ordered.
#[derive(Clone, Debug)]
pub struct LocalFavorites {
    path: PathBuf,
    posts: Arc<RoaringBitmap>,
}

impl LocalFavorites {
    pub fn load(path: PathBuf) -> Result<Self> {
        let posts = if path
            .try_exists()
            .with_context(|| format!("inspect {}", path.display()))?
        {
            read_bitmap(&path)?
        } else {
            RoaringBitmap::new()
        };
        Ok(Self {
            path,
            posts: Arc::new(posts),
        })
    }

    pub fn contains(&self, id: PostId) -> bool {
        self.posts.contains(id.0)
    }

    pub fn snapshot(&self) -> Arc<RoaringBitmap> {
        Arc::clone(&self.posts)
    }

    /// Flip one post and durably commit before exposing the new snapshot.
    pub fn toggle(&mut self, id: PostId) -> Result<bool> {
        let mut next = (*self.posts).clone();
        let favorite = if next.remove(id.0) {
            false
        } else {
            let _inserted = next.insert(id.0);
            true
        };
        write_bitmap(&self.path, &next)?;
        self.posts = Arc::new(next);
        Ok(favorite)
    }
}

fn read_bitmap(path: &Path) -> Result<RoaringBitmap> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut input = BufReader::new(file);
    let mut magic = [0_u8; MAGIC.len()];
    input
        .read_exact(&mut magic)
        .with_context(|| format!("read {} header", path.display()))?;
    if &magic != MAGIC {
        bail!("{} is not an ABV favorites file", path.display());
    }
    let posts = RoaringBitmap::deserialize_from(&mut input)
        .with_context(|| format!("decode {}", path.display()))?;
    let mut tail = [0_u8; 1];
    if input
        .read(&mut tail)
        .with_context(|| format!("verify {}", path.display()))?
        != 0
    {
        bail!("{} has trailing bytes", path.display());
    }
    Ok(posts)
}

fn write_bitmap(path: &Path, posts: &RoaringBitmap) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("favorites path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    crate::durable::replace(path, |file| {
        let mut output = BufWriter::new(file);
        output.write_all(MAGIC)?;
        posts.serialize_into(&mut output)?;
        output.flush()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_durable_toggles_reach_readers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("favorites.roar");
        let mut favorites = LocalFavorites::load(path.clone())?;
        let id = PostId(42);
        let before = favorites.snapshot();

        fs::create_dir(&path)?;
        assert!(favorites.toggle(id).is_err());
        assert!(!favorites.contains(id));
        fs::remove_dir(&path)?;

        assert!(favorites.toggle(id)?);
        assert!(!before.contains(id.0));
        let mut reopened = LocalFavorites::load(path.clone())?;
        assert!(!reopened.toggle(id)?);
        assert!(!LocalFavorites::load(path)?.contains(id));
        Ok(())
    }
}
