//! Pure query, disjunctive faceting, scope counting, and deterministic sorting for browsing.

use crate::{collections::Collections, library::Wallpaper, media::Resolution};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    Favourites,
    Collection(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    #[default]
    Title,
    Added,
    Updated,
    Size,
}

impl SortKey {
    pub const ALL: [Self; 4] = [Self::Title, Self::Added, Self::Updated, Self::Size];

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Added => "Date added",
            Self::Updated => "Date updated",
            Self::Size => "File size",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResolutionClass {
    Uhd4k,
    Qhd1440p,
    Fhd1080p,
    Hd720p,
    Below720p,
    Ultrawide21_9,
    SuperUltrawide32_9,
    TripleWide,
    Portrait,
    Dynamic,
    #[default]
    Unknown,
}

impl ResolutionClass {
    pub fn from_resolution(res: Resolution) -> Self {
        match res {
            Resolution::Dynamic => Self::Dynamic,
            Resolution::Unknown => Self::Unknown,
            Resolution::Fixed { width, height } => {
                if width == 0 || height == 0 {
                    return Self::Unknown;
                }
                let w = u64::from(width);
                let h = u64::from(height);
                if h > w {
                    Self::Portrait
                } else if w * 10 >= h * 45 {
                    Self::TripleWide
                } else if w >= h * 3 {
                    Self::SuperUltrawide32_9
                } else if w * 10 >= h * 22 {
                    Self::Ultrawide21_9
                } else if height >= 2160 {
                    Self::Uhd4k
                } else if height >= 1440 {
                    Self::Qhd1440p
                } else if height >= 1080 {
                    Self::Fhd1080p
                } else if height >= 720 {
                    Self::Hd720p
                } else {
                    Self::Below720p
                }
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Uhd4k => "4K and above",
            Self::Qhd1440p => "1440p",
            Self::Fhd1080p => "1080p",
            Self::Hd720p => "720p",
            Self::Below720p => "Below 720p",
            Self::Ultrawide21_9 => "Ultrawide 21:9",
            Self::SuperUltrawide32_9 => "Super ultrawide 32:9",
            Self::TripleWide => "Triple wide",
            Self::Portrait => "Portrait",
            Self::Dynamic => "Dynamic",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContentRating {
    Everyone,
    Questionable,
    Mature,
    Other(String),
    #[default]
    Unrated,
}

impl ContentRating {
    pub fn from_raw(raw: Option<&str>) -> Self {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Unrated;
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "everyone" => Self::Everyone,
            "questionable" => Self::Questionable,
            "mature" => Self::Mature,
            _ => Self::Other(trimmed.to_owned()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Everyone => "Everyone",
            Self::Questionable => "Questionable",
            Self::Mature => "Mature",
            Self::Other(s) => s.as_str(),
            Self::Unrated => "Not rated",
        }
    }
}

/// Precomputed lowercase search, facet, and sort fields cached per `Wallpaper`.
#[derive(Clone, Debug, Default)]
pub struct SearchMeta {
    pub title_lower: String,
    pub description_lower: String,
    pub kind_lower: String,
    pub tags_lower: Vec<String>,
    pub rating: ContentRating,
    pub resolution_class: ResolutionClass,
}

impl SearchMeta {
    pub fn build(
        title: &str,
        description: &str,
        kind: &str,
        tags: &[String],
        content_rating: Option<&str>,
        resolution: Resolution,
    ) -> Self {
        Self {
            title_lower: title.to_lowercase(),
            description_lower: description.to_lowercase(),
            kind_lower: kind.to_ascii_lowercase(),
            tags_lower: tags.iter().map(|t| t.to_lowercase()).collect(),
            rating: ContentRating::from_raw(content_rating),
            resolution_class: ResolutionClass::from_resolution(resolution),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub scope: Scope,
    pub kinds: BTreeSet<String>,
    pub ratings: BTreeSet<ContentRating>,
    pub resolutions: BTreeSet<ResolutionClass>,
    pub tags: BTreeSet<String>,
}

impl Query {
    pub fn active_filter_count(&self) -> usize {
        self.kinds.len() + self.ratings.len() + self.resolutions.len() + self.tags.len()
    }

    pub fn has_active_filters(&self) -> bool {
        self.active_filter_count() > 0
    }

    pub fn has_search_text(&self) -> bool {
        !self.text.trim().is_empty()
    }

    pub fn has_search_or_filters(&self) -> bool {
        self.has_search_text() || self.has_active_filters()
    }

    pub fn clear_filters(&mut self) {
        self.kinds.clear();
        self.ratings.clear();
        self.resolutions.clear();
        self.tags.clear();
    }

    pub fn clear_search_and_filters(&mut self) {
        self.text.clear();
        self.clear_filters();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facets {
    pub kinds: BTreeMap<String, usize>,
    pub ratings: BTreeMap<ContentRating, usize>,
    pub resolutions: BTreeMap<ResolutionClass, usize>,
    pub tags: BTreeMap<String, usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeCounts {
    pub all: usize,
    pub favourites: usize,
    pub collections: BTreeMap<String, usize>,
}

fn search_terms(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_lowercase).collect()
}

fn matches_scope(item: &Wallpaper, collections: &Collections, scope: &Scope) -> bool {
    match scope {
        Scope::All => true,
        Scope::Favourites => collections.is_favourite(&item.id),
        Scope::Collection(name) => collections.in_collection(name, &item.id),
    }
}

fn matches_terms(item: &Wallpaper, terms: &[String]) -> bool {
    terms.iter().all(|term| {
        item.meta.title_lower.contains(term)
            || item.meta.description_lower.contains(term)
            || item.id.contains(term)
            || item.meta.tags_lower.iter().any(|t| t.contains(term))
    })
}

fn matches_kinds(item: &Wallpaper, kinds: &BTreeSet<String>) -> bool {
    kinds.is_empty() || kinds.contains(&item.meta.kind_lower)
}

fn matches_ratings(item: &Wallpaper, ratings: &BTreeSet<ContentRating>) -> bool {
    ratings.is_empty() || ratings.contains(&item.meta.rating)
}

fn matches_resolutions(item: &Wallpaper, resolutions: &BTreeSet<ResolutionClass>) -> bool {
    resolutions.is_empty() || resolutions.contains(&item.meta.resolution_class)
}

fn matches_tags(item: &Wallpaper, tags: &BTreeSet<String>) -> bool {
    tags.is_empty() || item.tags.iter().any(|t| tags.contains(t))
}

fn compare_optional_desc_or_asc(a: Option<i64>, b: Option<i64>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            let ord = a.cmp(&b);
            if descending { ord.reverse() } else { ord }
        }
        // Missing dates always sort last regardless of direction.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_items(a: &Wallpaper, b: &Wallpaper, sort: Sort) -> Ordering {
    let primary = match sort.key {
        SortKey::Title => {
            let ord = a.meta.title_lower.cmp(&b.meta.title_lower);
            if sort.descending { ord.reverse() } else { ord }
        }
        SortKey::Added => compare_optional_desc_or_asc(a.added, b.added, sort.descending),
        SortKey::Updated => compare_optional_desc_or_asc(a.updated, b.updated, sort.descending),
        SortKey::Size => {
            let ord = a.size.cmp(&b.size);
            if sort.descending { ord.reverse() } else { ord }
        }
    };
    // Tie-breakers are always ascending for deterministic order.
    primary
        .then_with(|| a.meta.title_lower.cmp(&b.meta.title_lower))
        .then_with(|| a.id.cmp(&b.id))
}

/// Returns visible item indices filtered by `allowed`, `query`, and `collections`,
/// sorted deterministically according to `sort`.
pub fn visible(
    items: &[Wallpaper],
    allowed: impl Fn(usize) -> bool,
    collections: &Collections,
    query: &Query,
    sort: Sort,
) -> Vec<usize> {
    let terms = search_terms(&query.text);
    let mut indices: Vec<usize> = (0..items.len())
        .filter(|&i| {
            let item = &items[i];
            allowed(i)
                && matches_scope(item, collections, &query.scope)
                && matches_terms(item, &terms)
                && matches_kinds(item, &query.kinds)
                && matches_ratings(item, &query.ratings)
                && matches_resolutions(item, &query.resolutions)
                && matches_tags(item, &query.tags)
        })
        .collect();
    indices.sort_by(|&a, &b| compare_items(&items[a], &items[b], sort));
    indices
}

/// Computes disjunctive facet counts: for each facet F, counts items matching
/// `allowed + scope + search text + all active facets other than F`.
/// Selected values with 0 matches are still included so they can be unchecked.
pub fn facets(
    items: &[Wallpaper],
    allowed: impl Fn(usize) -> bool,
    collections: &Collections,
    query: &Query,
) -> Facets {
    let terms = search_terms(&query.text);
    let mut out = Facets::default();

    for (i, item) in items.iter().enumerate() {
        if !allowed(i)
            || !matches_scope(item, collections, &query.scope)
            || !matches_terms(item, &terms)
        {
            continue;
        }
        let ok_kind = matches_kinds(item, &query.kinds);
        let ok_rating = matches_ratings(item, &query.ratings);
        let ok_res = matches_resolutions(item, &query.resolutions);
        let ok_tags = matches_tags(item, &query.tags);

        if ok_rating && ok_res && ok_tags {
            *out.kinds.entry(item.meta.kind_lower.clone()).or_insert(0) += 1;
        }
        if ok_kind && ok_res && ok_tags {
            *out.ratings.entry(item.meta.rating.clone()).or_insert(0) += 1;
        }
        if ok_kind && ok_rating && ok_tags {
            *out.resolutions
                .entry(item.meta.resolution_class)
                .or_insert(0) += 1;
        }
        if ok_kind && ok_rating && ok_res {
            for tag in &item.tags {
                *out.tags.entry(tag.clone()).or_insert(0) += 1;
            }
        }
    }

    for k in &query.kinds {
        out.kinds.entry(k.clone()).or_insert(0);
    }
    for r in &query.ratings {
        out.ratings.entry(r.clone()).or_insert(0);
    }
    for res in &query.resolutions {
        out.resolutions.entry(*res).or_insert(0);
    }
    for t in &query.tags {
        out.tags.entry(t.clone()).or_insert(0);
    }
    out
}

/// Counts installed items passing `allowed` for each scope entry.
pub fn scope_counts(
    items: &[Wallpaper],
    allowed: impl Fn(usize) -> bool,
    collections: &Collections,
) -> ScopeCounts {
    let mut counts = ScopeCounts {
        all: 0,
        favourites: 0,
        collections: collections
            .collections
            .keys()
            .map(|name| (name.clone(), 0))
            .collect(),
    };
    for (i, item) in items.iter().enumerate() {
        if !allowed(i) {
            continue;
        }
        counts.all += 1;
        if collections.is_favourite(&item.id) {
            counts.favourites += 1;
        }
        for (name, members) in &collections.collections {
            if members.contains(&item.id) {
                *counts.collections.entry(name.clone()).or_insert(0) += 1;
            }
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[allow(clippy::too_many_arguments)]
    fn make_item(
        id: &str,
        title: &str,
        kind: &str,
        tags: &[&str],
        desc: &str,
        rating: Option<&str>,
        resolution: Resolution,
        size: u64,
        added: Option<i64>,
        updated: Option<i64>,
    ) -> Wallpaper {
        let tags: Vec<String> = tags.iter().map(|s| (*s).into()).collect();
        let meta = SearchMeta::build(title, desc, kind, &tags, rating, resolution);
        Wallpaper {
            id: id.into(),
            directory: PathBuf::from("/fixture").join(id),
            title: title.into(),
            kind: kind.into(),
            unsupported: None,
            tags,
            description: desc.into(),
            properties: serde_json::Value::Null,
            audio_reactive: false,
            cursor_events: false,
            cursor_button: false,
            preview: None,
            content_rating: rating.map(String::from),
            resolution,
            size,
            updated,
            added,
            steam: None,
            meta,
        }
    }

    #[test]
    fn resolution_classification_covers_all_aspect_and_height_buckets() {
        use ResolutionClass::*;
        let cls = |w, h| {
            ResolutionClass::from_resolution(Resolution::Fixed {
                width: w,
                height: h,
            })
        };
        assert_eq!(cls(1080, 1920), Portrait);
        assert_eq!(cls(5760, 1080), TripleWide);
        assert_eq!(cls(5120, 1440), SuperUltrawide32_9);
        assert_eq!(cls(3440, 1440), Ultrawide21_9);
        assert_eq!(cls(3840, 2160), Uhd4k);
        assert_eq!(cls(2560, 1440), Qhd1440p);
        assert_eq!(cls(1920, 1080), Fhd1080p);
        assert_eq!(cls(1280, 720), Hd720p);
        assert_eq!(cls(800, 600), Below720p);
        assert_eq!(cls(0, 1080), Unknown);
        assert_eq!(
            ResolutionClass::from_resolution(Resolution::Dynamic),
            Dynamic
        );
        assert_eq!(
            ResolutionClass::from_resolution(Resolution::Unknown),
            Unknown
        );
    }

    #[test]
    fn search_supports_unicode_case_multi_term_and_all_fields() {
        let items = vec![
            make_item(
                "1001",
                "Étoile Nocturne",
                "Scene",
                &["Space", "Calm"],
                "Deep starfield over mountains",
                Some("Everyone"),
                Resolution::Fixed {
                    width: 3840,
                    height: 2160,
                },
                100,
                Some(10),
                Some(20),
            ),
            make_item(
                "2002",
                "Neon Rain",
                "Video",
                &["Cyberpunk"],
                "City streets at night",
                Some("Mature"),
                Resolution::Fixed {
                    width: 1920,
                    height: 1080,
                },
                500,
                Some(30),
                None,
            ),
        ];
        let cols = Collections::default();

        // Unicode case + description + tag across multiple terms
        let q = Query {
            text: "étoile starfield calm".into(),
            ..Default::default()
        };
        assert_eq!(
            visible(&items, |_| true, &cols, &q, Sort::default()),
            vec![0]
        );

        // Workshop ID match
        let q = Query {
            text: "2002".into(),
            ..Default::default()
        };
        assert_eq!(
            visible(&items, |_| true, &cols, &q, Sort::default()),
            vec![1]
        );

        // Missing term fails AND
        let q = Query {
            text: "étoile cyberpunk".into(),
            ..Default::default()
        };
        assert!(visible(&items, |_| true, &cols, &q, Sort::default()).is_empty());
    }

    #[test]
    fn facets_are_or_within_and_across_with_disjunctive_counts() {
        let items = vec![
            make_item(
                "1",
                "A",
                "scene",
                &["Nature", "Calm"],
                "",
                Some("Everyone"),
                Resolution::Fixed {
                    width: 3840,
                    height: 2160,
                },
                10,
                None,
                None,
            ),
            make_item(
                "2",
                "B",
                "video",
                &["Nature"],
                "",
                Some("Questionable"),
                Resolution::Fixed {
                    width: 1920,
                    height: 1080,
                },
                20,
                None,
                None,
            ),
            make_item(
                "3",
                "C",
                "web",
                &["Abstract"],
                "",
                None,
                Resolution::Dynamic,
                30,
                None,
                None,
            ),
        ];
        let cols = Collections::default();

        let mut q = Query::default();
        q.kinds.insert("scene".into());
        let f = facets(&items, |_| true, &cols, &q);
        // Kind facet stays disjunctive (all 3 kinds visible with count 1)
        assert_eq!(f.kinds.get("scene"), Some(&1));
        assert_eq!(f.kinds.get("video"), Some(&1));
        assert_eq!(f.kinds.get("web"), Some(&1));
        // Other facets reflect the active kind=scene filter (only item 0)
        assert_eq!(f.ratings.get(&ContentRating::Everyone), Some(&1));
        assert_eq!(f.ratings.get(&ContentRating::Questionable), None);
        assert_eq!(f.resolutions.get(&ResolutionClass::Uhd4k), Some(&1));

        // OR within facet: scene OR video
        q.kinds.insert("video".into());
        assert_eq!(
            visible(&items, |_| true, &cols, &q, Sort::default()),
            vec![0, 1]
        );

        // AND across facets: (scene OR video) AND 1080p -> only item 1
        q.resolutions.insert(ResolutionClass::Fhd1080p);
        assert_eq!(
            visible(&items, |_| true, &cols, &q, Sort::default()),
            vec![1]
        );
    }

    #[test]
    fn sorting_puts_missing_dates_last_and_keeps_tie_breakers_ascending() {
        let items = vec![
            make_item(
                "10",
                "Beta",
                "scene",
                &[],
                "",
                None,
                Resolution::Unknown,
                200,
                Some(100),
                None,
            ),
            make_item(
                "20",
                "Alpha",
                "scene",
                &[],
                "",
                None,
                Resolution::Unknown,
                200,
                None,
                Some(50),
            ),
            make_item(
                "05",
                "Alpha",
                "scene",
                &[],
                "",
                None,
                Resolution::Unknown,
                200,
                Some(300),
                Some(50),
            ),
            make_item(
                "30",
                "Gamma",
                "scene",
                &[],
                "",
                None,
                Resolution::Unknown,
                50,
                Some(200),
                Some(10),
            ),
        ];
        let cols = Collections::default();
        let q = Query::default();

        // Size descending: ties (200) must still break ascending by title ("Alpha" < "Beta") then ID ("05" < "20")
        let by_size_desc = visible(
            &items,
            |_| true,
            &cols,
            &q,
            Sort {
                key: SortKey::Size,
                descending: true,
            },
        );
        assert_eq!(by_size_desc, vec![2, 1, 0, 3]);

        // Added ascending: None (index 1) must still come LAST
        let by_added_asc = visible(
            &items,
            |_| true,
            &cols,
            &q,
            Sort {
                key: SortKey::Added,
                descending: false,
            },
        );
        assert_eq!(by_added_asc, vec![0, 3, 2, 1]);

        // Added descending: None (index 1) must STILL come LAST
        let by_added_desc = visible(
            &items,
            |_| true,
            &cols,
            &q,
            Sort {
                key: SortKey::Added,
                descending: true,
            },
        );
        assert_eq!(by_added_desc, vec![2, 3, 0, 1]);
    }
}
