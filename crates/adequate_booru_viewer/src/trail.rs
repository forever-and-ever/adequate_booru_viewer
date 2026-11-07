//! The trail: every place the workbench has shown, as a tree of cairns. A
//! pivot or a filter-library load leaves a cairn; back and forward walk the
//! tree, and an edit revises the cairn the user stands at.

use serde::{Deserialize, Serialize};

use crate::{
    configuration::{FilterName, FilterSelection},
    model::{PostId, Query},
};

/// Cairns kept; past it the stalest tip is trimmed.
const CAP: usize = 32;

/// A cairn's place in its trail; a push may renumber every cairn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CairnId(usize);

/// One place the workbench showed, and the result the user stood on when
/// they last left it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cairn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<usize>,
    pub filter: FilterSelection,
    /// A saved filter's query when last shown, should the filter vanish.
    #[serde(with = "stored_query")]
    pub query: Query,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<PostId>,
    /// Stamp of the last arrival or departure: forward retraces the freshest
    /// child, and trimming takes the stalest tip.
    visited: u64,
}

impl Cairn {
    /// Whether this cairn marks the place `filter` and `query` show; a saved
    /// filter is one place however its query changes.
    fn marks(&self, filter: &FilterSelection, query: &Query) -> bool {
        self.filter == *filter && (self.filter.saved().is_some() || self.query == *query)
    }

    /// The crumb: a filter's name, or the query less the rating constraint
    /// every pivot carries.
    pub fn label(&self) -> String {
        match &self.filter {
            FilterSelection::Saved { name } => name.to_string(),
            FilterSelection::LocalFavorites => "♥ favorites".to_owned(),
            FilterSelection::Scratch => {
                let gist = self.query.unrated().to_text();
                if !gist.is_empty() {
                    gist
                } else if self.query.is_empty() {
                    "neutral query".to_owned()
                } else {
                    self.query.to_text()
                }
            }
        }
    }
}

/// The cairns, each after its parent, so the first is the root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "Ledger")]
pub struct Trail {
    here: usize,
    cairns: Vec<Cairn>,
}

/// A trail as stored, before its shape is proven.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    here: usize,
    cairns: Vec<Cairn>,
}

impl TryFrom<Ledger> for Trail {
    type Error = &'static str;

    fn try_from(Ledger { here, cairns }: Ledger) -> Result<Self, Self::Error> {
        let rooted = cairns.first().is_some_and(|root| root.parent.is_none());
        let ordered = cairns
            .iter()
            .enumerate()
            .skip(1)
            .all(|(id, cairn)| cairn.parent.is_some_and(|parent| parent < id));
        if rooted && ordered && here < cairns.len() {
            Ok(Self { here, cairns })
        } else {
            Err("a trail is one tree, each cairn after its parent")
        }
    }
}

impl Default for Trail {
    fn default() -> Self {
        Self {
            here: 0,
            cairns: vec![Cairn {
                parent: None,
                filter: FilterSelection::Scratch,
                query: Query::default(),
                anchor: None,
                visited: 0,
            }],
        }
    }
}

impl Trail {
    pub fn here(&self) -> CairnId {
        CairnId(self.here)
    }

    pub fn cairn(&self, CairnId(id): CairnId) -> &Cairn {
        &self.cairns[id]
    }

    /// Where back leads.
    pub fn behind(&self) -> Option<CairnId> {
        self.cairns[self.here].parent.map(CairnId)
    }

    /// What forward retraces from here, nearest first.
    pub fn ahead(&self) -> impl Iterator<Item = CairnId> + '_ {
        std::iter::successors(self.heir(self.here), |&id| self.heir(id)).map(CairnId)
    }

    /// The root through here.
    pub fn path(&self) -> Vec<CairnId> {
        let mut path: Vec<_> = std::iter::successors(Some(self.here), |&id| self.cairns[id].parent)
            .map(CairnId)
            .collect();
        path.reverse();
        path
    }

    /// `id`'s children, freshest first.
    pub fn branches(&self, CairnId(id): CairnId) -> Vec<CairnId> {
        let mut branches: Vec<_> = self.children(id).collect();
        branches.sort_by_key(|&child| std::cmp::Reverse(self.cairns[child].visited));
        branches.into_iter().map(CairnId).collect()
    }

    /// Records what the workbench shows where the user stands.
    pub fn revise(&mut self, filter: FilterSelection, query: Query) {
        let here = &mut self.cairns[self.here];
        here.filter = filter;
        here.query = query;
    }

    /// Leaves here, standing on `foothold`, for the place `filter` and `query`
    /// show, to arrive at `anchor`. A child marking that place is revisited
    /// rather than repeated; a push to here stays put.
    pub fn push(
        &mut self,
        foothold: Option<PostId>,
        filter: &FilterSelection,
        query: &Query,
        anchor: Option<PostId>,
    ) {
        if self.cairns[self.here].marks(filter, query) {
            return;
        }
        let known = self
            .children(self.here)
            .find(|&child| self.cairns[child].marks(filter, query));
        let to = known.unwrap_or_else(|| {
            self.cairns.push(Cairn {
                parent: Some(self.here),
                filter: filter.clone(),
                query: query.clone(),
                anchor: None,
                visited: 0,
            });
            self.cairns.len() - 1
        });
        self.cairns[to].anchor = anchor;
        let _arrival = self.visit(CairnId(to), foothold);
        self.trim();
    }

    /// Leaves here, standing on `foothold`, for `to`.
    pub fn visit(&mut self, CairnId(to): CairnId, foothold: Option<PostId>) -> &Cairn {
        let stamp = self
            .cairns
            .iter()
            .map(|cairn| cairn.visited)
            .max()
            .unwrap_or(0)
            + 1;
        let here = &mut self.cairns[self.here];
        here.anchor = foothold;
        here.visited = stamp;
        self.here = to;
        let arrival = &mut self.cairns[to];
        arrival.visited = stamp + 1;
        arrival
    }

    /// Follows a saved filter's rename.
    pub fn rename(&mut self, from: &FilterName, to: &FilterName) {
        for cairn in &mut self.cairns {
            if cairn.filter.saved() == Some(from) {
                cairn.filter = FilterSelection::Saved { name: to.clone() };
            }
        }
    }

    /// Demotes the cairns of vanished saved filters to the queries they last
    /// showed.
    pub fn reconcile(&mut self, kept: impl Fn(&FilterName) -> bool) {
        for cairn in &mut self.cairns {
            if cairn.filter.saved().is_some_and(|name| !kept(name)) {
                cairn.filter = FilterSelection::Scratch;
            }
        }
    }

    fn children(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        self.cairns
            .iter()
            .enumerate()
            .filter(move |(_, cairn)| cairn.parent == Some(id))
            .map(|(child, _)| child)
    }

    fn heir(&self, id: usize) -> Option<usize> {
        self.children(id)
            .max_by_key(|&child| self.cairns[child].visited)
    }

    /// Trims the stalest tips other than here, a tip being a leaf or a root
    /// with one child, until the trail fits its cap. Removal keeps every
    /// cairn after its parent: a root's only child is the second cairn.
    fn trim(&mut self) {
        while self.cairns.len() > CAP {
            let Some(tip) = (0..self.cairns.len())
                .filter(|&id| {
                    id != self.here
                        && self.children(id).count() + usize::from(self.cairns[id].parent.is_some())
                            <= 1
                })
                .min_by_key(|&id| self.cairns[id].visited)
            else {
                unreachable!("every tree of two or more cairns has two tips");
            };
            let _trimmed = self.cairns.remove(tip);
            for cairn in &mut self.cairns {
                cairn.parent = cairn
                    .parent
                    .filter(|&parent| parent != tip)
                    .map(|parent| parent - usize::from(parent > tip));
            }
            self.here -= usize::from(self.here > tip);
        }
    }
}

/// A stored query: its filter-expression text, or its tree where the text
/// cannot say it, as of an empty group the user has yet to fill. Text alone
/// would fail every later save of the session state.
mod stored_query {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

    use crate::{filter_expression, model::Query};

    pub fn serialize<S: Serializer>(query: &Query, serializer: S) -> Result<S::Ok, S::Error> {
        match filter_expression::render(query) {
            Ok(text) => text.serialize(serializer),
            Err(_) => query.serialize(serializer),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Query, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Text(String),
            Tree(Query),
        }
        match Stored::deserialize(deserializer)? {
            Stored::Text(text) => filter_expression::parse(&text).map_err(D::Error::custom),
            Stored::Tree(query) => Ok(query),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{filter_expression, model::BoolOp};

    /// Random walks keep one rooted tree within the cap, keep forward the
    /// inverse of back, and survive storage, an empty group included.
    /// Trimming renumbers cairns: an index slip there corrupts the stored
    /// trail, and the whole session state decays to defaults on the next
    /// launch.
    #[test]
    fn walks_keep_one_tree() -> Result<(), Box<dyn std::error::Error>> {
        let names: Vec<FilterName> = ["work", "play"]
            .into_iter()
            .filter_map(FilterName::forge)
            .collect();
        let mut places = vec![(FilterSelection::LocalFavorites, Query::default())];
        for text in ["", "a", "b AND rating:g", "c OR d"] {
            places.push((FilterSelection::Scratch, filter_expression::parse(text)?));
        }
        let mut hollow = Query::default();
        let _group = hollow.push_group(&[], BoolOp::Or);
        places.push((FilterSelection::Scratch, hollow));
        for name in &names {
            let filter = FilterSelection::Saved { name: name.clone() };
            places.push((filter, filter_expression::parse("rating:g")?));
        }
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut roll = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        let mut trail = Trail::default();
        let mut full = false;
        for step in 0..800_u32 {
            match roll(8) {
                0..=2 => {
                    let (filter, query) = &places[roll(places.len())];
                    trail.push(Some(PostId(step)), filter, query, None);
                }
                3 => {
                    if let Some(back) = trail.behind() {
                        let left = trail.here();
                        let _back = trail.visit(back, None);
                        assert_eq!(trail.ahead().next(), Some(left));
                    }
                }
                4 => {
                    let next = trail.ahead().next();
                    if let Some(next) = next {
                        let _forward = trail.visit(next, None);
                    }
                }
                5 => {
                    let _jump = trail.visit(CairnId(roll(trail.cairns.len())), None);
                }
                6 => trail.rename(&names[0], &names[1]),
                _ => trail.reconcile(|name| *name != names[1]),
            }
            assert!(trail.cairns.len() <= CAP);
            full |= trail.cairns.len() == CAP;
            let ledger = Ledger {
                here: trail.here,
                cairns: trail.cairns.clone(),
            };
            assert_eq!(Trail::try_from(ledger)?, trail);
            if step % 16 == 0 {
                let stored = toml::to_string_pretty(&trail)?;
                assert_eq!(toml::from_str::<Trail>(&stored)?, trail);
            }
        }
        assert!(full, "the walk never trimmed");
        Ok(())
    }
}
