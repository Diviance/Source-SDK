//! Typed builders and parsers for the 11 structured metadata families in `sourceext.v2`.

use mv_ext_proto::v2;
use std::collections::HashSet;

/// Parses an upstream status string into [`v2::WorkStatus`].
///
/// Correctly separates [`v2::WorkStatus::OnHiatus`] (`6`) and
/// [`v2::WorkStatus::Cancelled`] (`5`) from `Licensed` (`3`) / `PublishingFinished` (`4`),
/// fixing the 7-extension status enum bug from SDK v1.
#[must_use]
pub fn parse_work_status(raw: &str) -> v2::WorkStatus {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return v2::WorkStatus::Unknown;
    }

    // Check PublishingFinished before "publishing" / "finished" so substring checks don't collide.
    if lower.contains("publishing finished") || lower.contains("publication complete") {
        return v2::WorkStatus::PublishingFinished;
    }
    if lower.contains("hiatus")
        || lower.contains("on hold")
        || lower.contains("on-hold")
        || lower == "hold"
        || lower.contains("paused")
        || lower.contains("suspended")
    {
        return v2::WorkStatus::OnHiatus;
    }
    if lower.contains("cancel")
        || lower.contains("abandon")
        || lower.contains("dropped")
        || lower.contains("discontinued")
        || lower == "axed"
    {
        return v2::WorkStatus::Cancelled;
    }
    if lower.contains("licensed") {
        return v2::WorkStatus::Licensed;
    }
    if lower.contains("completed")
        || lower == "complete"
        || lower.contains("finished")
        || lower.contains("ended")
    {
        return v2::WorkStatus::Completed;
    }
    if lower.contains("ongoing")
        || lower.contains("updating")
        || lower.contains("publishing")
        || lower.contains("releasing")
        || lower.contains("in progress")
    {
        return v2::WorkStatus::Ongoing;
    }
    v2::WorkStatus::Unknown
}

/// Parses an upstream format/type string into [`v2::WorkType`].
#[must_use]
pub fn parse_work_type(raw: &str) -> v2::WorkType {
    let norm = raw.trim().to_ascii_lowercase();
    match norm.as_str() {
        "manga" => v2::WorkType::Manga,
        "manhwa" => v2::WorkType::Manhwa,
        "manhua" => v2::WorkType::Manhua,
        "doujinshi" | "doujin" => v2::WorkType::Doujinshi,
        "oneshot" | "one-shot" | "one shot" => v2::WorkType::Oneshot,
        "webtoon" | "webcomic" | "long strip" => v2::WorkType::Webtoon,
        "artist cg" | "artist_cg" | "artistcg" => v2::WorkType::ArtistCg,
        "game cg" | "game_cg" | "gamecg" => v2::WorkType::GameCg,
        "image set" | "image_set" | "imageset" => v2::WorkType::ImageSet,
        "anime" => v2::WorkType::Anime,
        "oel" => v2::WorkType::Oel,
        "comic" | "comics" | "western" => v2::WorkType::Comic,
        "other" => v2::WorkType::Other,
        _ => v2::WorkType::Unknown,
    }
}

/// Normalizes a non-negative decimal chapter/volume string (e.g. `"003"` → `"3"`, `"12.50"` → `"12.5"`).
#[must_use]
pub fn normalize_decimal_str(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (int_part, frac_part) = match trimmed.split_once('.') {
        Some((i, f)) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (i, Some(f))
        }
        None => (trimmed, None),
    };

    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let int_norm = int_part.trim_start_matches('0');
    let int_clean = if int_norm.is_empty() { "0" } else { int_norm };

    match frac_part {
        Some(f) => {
            let f_clean = f.trim_end_matches('0');
            if f_clean.is_empty() {
                Some(int_clean.to_owned())
            } else {
                Some(format!("{int_clean}.{f_clean}"))
            }
        }
        None => Some(int_clean.to_owned()),
    }
}

fn non_blank(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Fluent builder for [`v2::MangaDetails`] covering all 11 structured metadata families.
#[derive(Debug, Clone)]
pub struct MangaDetailsBuilder {
    inner: v2::MangaDetails,
    seen_alt_titles: HashSet<String>,
    seen_covers: HashSet<String>,
    seen_credits: HashSet<(i32, String)>,
    seen_terms: HashSet<(i32, String)>,
    seen_links: HashSet<String>,
}

impl MangaDetailsBuilder {
    #[must_use]
    pub fn new(
        stable_key: impl Into<String>,
        canonical_url: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            inner: v2::MangaDetails {
                stable_key: stable_key.into(),
                canonical_url: canonical_url.into(),
                title: title.into(),
                ..Default::default()
            },
            seen_alt_titles: HashSet::new(),
            seen_covers: HashSet::new(),
            seen_credits: HashSet::new(),
            seen_terms: HashSet::new(),
            seen_links: HashSet::new(),
        }
    }

    #[must_use]
    pub fn upstream_id(mut self, id: impl Into<String>) -> Self {
        self.inner.upstream_id = non_blank(&id.into());
        self
    }

    #[must_use]
    pub fn raw_title(mut self, raw: impl Into<String>) -> Self {
        self.inner.raw_title = non_blank(&raw.into());
        self
    }

    #[must_use]
    pub fn add_alt_title(
        mut self,
        label: impl Into<String>,
        language_code: Option<String>,
        title: impl Into<String>,
    ) -> Self {
        if let Some(title) = non_blank(&title.into()) {
            let key = title.to_lowercase();
            if self.seen_alt_titles.insert(key) {
                self.inner.alternate_titles.push(v2::AlternateTitle {
                    label: label.into(),
                    language_code: language_code.and_then(|c| non_blank(&c)),
                    title,
                });
            }
        }
        self
    }

    #[must_use]
    pub fn synopsis(mut self, synopsis: impl Into<String>) -> Self {
        self.inner.synopsis = non_blank(&synopsis.into());
        self
    }

    #[must_use]
    pub fn synopsis_opt(mut self, synopsis: Option<String>) -> Self {
        self.inner.synopsis = synopsis.and_then(|s| non_blank(&s));
        self
    }

    #[must_use]
    pub fn status(mut self, status: v2::WorkStatus) -> Self {
        self.inner.status = status as i32;
        self
    }

    #[must_use]
    pub fn status_str(self, raw: &str) -> Self {
        self.status(parse_work_status(raw))
    }

    #[must_use]
    pub fn work_type(mut self, work_type: v2::WorkType) -> Self {
        self.inner.work_type = work_type as i32;
        self
    }

    #[must_use]
    pub fn work_type_str(self, raw: &str) -> Self {
        self.work_type(parse_work_type(raw))
    }

    #[must_use]
    pub fn language_code(mut self, code: impl Into<String>) -> Self {
        self.inner.language_code = non_blank(&code.into());
        self
    }

    #[must_use]
    pub fn release_year(mut self, year: i32) -> Self {
        self.inner.release_year = Some(year);
        self
    }

    #[must_use]
    pub fn published_at_ms(mut self, ts_ms: i64) -> Self {
        self.inner.published_at_ms = Some(ts_ms);
        self
    }

    #[must_use]
    pub fn edition_label(mut self, label: impl Into<String>) -> Self {
        self.inner.edition_label = non_blank(&label.into());
        self
    }

    #[must_use]
    pub fn reported_page_count(mut self, count: i32) -> Self {
        self.inner.reported_page_count = Some(count);
        self
    }

    #[must_use]
    pub fn add_cover(mut self, url: impl Into<String>, label: Option<String>) -> Self {
        if let Some(url) = non_blank(&url.into())
            && self.seen_covers.insert(url.clone())
        {
            self.inner.covers.push(v2::CoverCandidate {
                url,
                label: label.and_then(|l| non_blank(&l)),
            });
        }
        self
    }

    #[must_use]
    pub fn add_credit(mut self, role: v2::CreditRole, name: impl Into<String>) -> Self {
        if let Some(name) = non_blank(&name.into()) {
            let role_i = role as i32;
            if self.seen_credits.insert((role_i, name.to_lowercase())) {
                self.inner.credits.push(v2::Credit { role: role_i, name });
            }
        }
        self
    }

    #[must_use]
    pub fn add_term(mut self, namespace: v2::TermNamespace, name: impl Into<String>) -> Self {
        if let Some(name) = non_blank(&name.into()) {
            let ns_i = namespace as i32;
            if self.seen_terms.insert((ns_i, name.to_lowercase())) {
                self.inner.terms.push(v2::Term {
                    namespace: ns_i,
                    name,
                });
            }
        }
        self
    }

    #[must_use]
    pub fn add_link(mut self, provider: impl Into<String>, url: impl Into<String>) -> Self {
        if let (Some(provider), Some(url)) = (non_blank(&provider.into()), non_blank(&url.into()))
            && self.seen_links.insert(url.clone())
        {
            self.inner.links.push(v2::ExternalLink { provider, url });
        }
        self
    }

    #[must_use]
    pub fn add_relation(
        mut self,
        relation_kind: impl Into<String>,
        target_key: impl Into<String>,
        target_title: Option<String>,
        target_url: Option<String>,
    ) -> Self {
        if let (Some(kind), Some(key)) = (
            non_blank(&relation_kind.into()),
            non_blank(&target_key.into()),
        ) {
            self.inner.relations.push(v2::WorkRelation {
                relation_kind: kind,
                target_key: key,
                target_title: target_title.and_then(|t| non_blank(&t)),
                target_url: target_url.and_then(|u| non_blank(&u)),
            });
        }
        self
    }

    #[must_use]
    pub fn stats(mut self, stats: v2::UpstreamStats) -> Self {
        self.inner.stats = Some(stats);
        self
    }

    #[must_use]
    pub fn provider_payload(mut self, payload: Vec<u8>) -> Self {
        self.inner.provider_payload = payload;
        self
    }

    #[must_use]
    pub fn initialized(mut self, initialized: bool) -> Self {
        self.inner.initialized = initialized;
        self
    }

    #[must_use]
    pub fn build(self) -> v2::MangaDetails {
        self.inner
    }
}

/// Fluent builder for [`v2::ChapterInfo`].
#[derive(Debug, Clone)]
pub struct ChapterInfoBuilder {
    inner: v2::ChapterInfo,
    seen_scanlators: HashSet<String>,
}

impl ChapterInfoBuilder {
    #[must_use]
    pub fn new(
        stable_key: impl Into<String>,
        canonical_url: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            inner: v2::ChapterInfo {
                stable_key: stable_key.into(),
                canonical_url: canonical_url.into(),
                name: name.into(),
                ..Default::default()
            },
            seen_scanlators: HashSet::new(),
        }
    }

    #[must_use]
    pub fn chapter_number(mut self, raw: &str) -> Self {
        self.inner.chapter_number = normalize_decimal_str(raw);
        self
    }

    #[must_use]
    pub fn chapter_number_opt(mut self, raw: Option<&str>) -> Self {
        self.inner.chapter_number = raw.and_then(normalize_decimal_str);
        self
    }

    #[must_use]
    pub fn volume_number(mut self, raw: &str) -> Self {
        self.inner.volume_number = normalize_decimal_str(raw);
        self
    }

    #[must_use]
    pub fn suffix(mut self, suffix: impl Into<String>) -> Self {
        self.inner.suffix = non_blank(&suffix.into());
        self
    }

    #[must_use]
    pub fn quality_label(mut self, label: impl Into<String>) -> Self {
        self.inner.quality_label = non_blank(&label.into());
        self
    }

    #[must_use]
    pub fn add_scanlator(mut self, name: impl Into<String>) -> Self {
        if let Some(name) = non_blank(&name.into())
            && !matches!(name.as_str(), "N/A" | "n/a" | "—" | "-" | "\u{200b}")
            && self.seen_scanlators.insert(name.to_lowercase())
        {
            self.inner.scanlators.push(name);
        }
        self
    }

    #[must_use]
    pub fn language_code(mut self, code: impl Into<String>) -> Self {
        self.inner.language_code = non_blank(&code.into());
        self
    }

    #[must_use]
    pub fn published_at_ms(mut self, ts_ms: i64) -> Self {
        self.inner.published_at_ms = Some(ts_ms);
        self
    }

    #[must_use]
    pub fn reported_page_count(mut self, count: i32) -> Self {
        self.inner.reported_page_count = Some(count);
        self
    }

    #[must_use]
    pub fn locked(mut self, locked: bool) -> Self {
        self.inner.is_locked = locked;
        self
    }

    #[must_use]
    pub fn price_amount(mut self, price: impl Into<String>) -> Self {
        self.inner.price_amount = non_blank(&price.into());
        self
    }

    #[must_use]
    pub fn provider_payload(mut self, payload: Vec<u8>) -> Self {
        self.inner.provider_payload = payload;
        self
    }

    #[must_use]
    pub fn build(self) -> v2::ChapterInfo {
        self.inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_work_status_without_hiatus_or_cancelled_bug() {
        assert_eq!(parse_work_status("Ongoing"), v2::WorkStatus::Ongoing);
        assert_eq!(parse_work_status("Updating"), v2::WorkStatus::Ongoing);
        assert_eq!(parse_work_status("Completed"), v2::WorkStatus::Completed);
        assert_eq!(parse_work_status("Licensed"), v2::WorkStatus::Licensed);
        assert_eq!(
            parse_work_status("Publishing Finished"),
            v2::WorkStatus::PublishingFinished
        );
        assert_eq!(parse_work_status("Cancelled"), v2::WorkStatus::Cancelled);
        assert_eq!(parse_work_status("Canceled"), v2::WorkStatus::Cancelled);
        assert_eq!(parse_work_status("Abandoned"), v2::WorkStatus::Cancelled);
        assert_eq!(parse_work_status("On Hold"), v2::WorkStatus::OnHiatus);
        assert_eq!(parse_work_status("On-Hold"), v2::WorkStatus::OnHiatus);
        assert_eq!(parse_work_status("Hiatus"), v2::WorkStatus::OnHiatus);
        assert_eq!(parse_work_status("unknown"), v2::WorkStatus::Unknown);
        assert_eq!(v2::WorkStatus::OnHiatus as i32, 6);
        assert_eq!(v2::WorkStatus::Cancelled as i32, 5);
    }

    #[test]
    fn parses_work_types() {
        assert_eq!(parse_work_type("Doujinshi"), v2::WorkType::Doujinshi);
        assert_eq!(parse_work_type("Artist CG"), v2::WorkType::ArtistCg);
        assert_eq!(parse_work_type("game_cg"), v2::WorkType::GameCg);
        assert_eq!(parse_work_type("Image Set"), v2::WorkType::ImageSet);
        assert_eq!(parse_work_type("one-shot"), v2::WorkType::Oneshot);
        assert_eq!(parse_work_type("Manhwa"), v2::WorkType::Manhwa);
        assert_eq!(parse_work_type("weird"), v2::WorkType::Unknown);
    }

    #[test]
    fn normalizes_decimals() {
        assert_eq!(normalize_decimal_str("003").as_deref(), Some("3"));
        assert_eq!(normalize_decimal_str("12.50").as_deref(), Some("12.5"));
        assert_eq!(normalize_decimal_str("0.500").as_deref(), Some("0.5"));
        assert_eq!(normalize_decimal_str("000.00").as_deref(), Some("0"));
        assert_eq!(normalize_decimal_str("0").as_deref(), Some("0"));
        assert_eq!(normalize_decimal_str("12."), None);
        assert_eq!(normalize_decimal_str("-1"), None);
        assert_eq!(normalize_decimal_str("abc"), None);
        assert_eq!(normalize_decimal_str(""), None);
    }

    #[test]
    fn builders_populate_and_deduplicate_all_families() {
        let d = MangaDetailsBuilder::new("k1", "https://ex.invalid/1", "Title")
            .upstream_id("1")
            .raw_title("[C] Title")
            .add_alt_title("Japanese", Some("ja".into()), "タイトル")
            .add_alt_title("Japanese", Some("ja".into()), "タイトル")
            .synopsis("  Pure prose. ")
            .status_str("On Hold")
            .work_type_str("Doujinshi")
            .language_code("en")
            .release_year(2025)
            .published_at_ms(1_700_000_000_000)
            .edition_label("Digital")
            .reported_page_count(32)
            .add_cover("https://ex.invalid/c.jpg", Some("front".into()))
            .add_cover("https://ex.invalid/c.jpg", Some("dup".into()))
            .add_credit(v2::CreditRole::Artist, "Alice")
            .add_credit(v2::CreditRole::Artist, "alice")
            .add_credit(v2::CreditRole::Circle, "CircleA")
            .add_term(v2::TermNamespace::Genre, "Comedy")
            .add_term(v2::TermNamespace::Genre, "comedy")
            .add_term(v2::TermNamespace::FemaleTag, "glasses")
            .add_link("mal", "https://myanimelist.net/manga/1")
            .add_relation("sequel", "k2", Some("Part 2".into()), None)
            .stats(v2::UpstreamStats {
                rating_score: Some(4.8),
                ..Default::default()
            })
            .initialized(true)
            .build();

        assert_eq!(d.status, v2::WorkStatus::OnHiatus as i32);
        assert_eq!(d.work_type, v2::WorkType::Doujinshi as i32);
        assert_eq!(d.alternate_titles.len(), 1);
        assert_eq!(d.covers.len(), 1);
        assert_eq!(d.credits.len(), 2);
        assert_eq!(d.terms.len(), 2);
        assert_eq!(d.links.len(), 1);
        assert_eq!(d.relations.len(), 1);
        assert_eq!(d.synopsis.as_deref(), Some("Pure prose."));

        let ch = ChapterInfoBuilder::new("k1/c1", "https://ex.invalid/1/c1", "Ch. 12.5")
            .chapter_number("012.50")
            .volume_number("02")
            .quality_label("Full")
            .add_scanlator("N/A")
            .add_scanlator("GroupA")
            .add_scanlator("groupa")
            .locked(true)
            .price_amount("1.99")
            .build();
        assert_eq!(ch.chapter_number.as_deref(), Some("12.5"));
        assert_eq!(ch.volume_number.as_deref(), Some("2"));
        assert_eq!(ch.scanlators, vec!["GroupA"]);
        assert!(ch.is_locked);
    }
}
