use crate::engine::Field;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const VIDEO_UPSCALE: &[&str] = &["off", "videoToolbox", "metalFx", "anime4k", "artcnn", "fsr"];
pub const ENTRY_LIVE: usize = 1000;
pub const ENTRY_FIELDS: usize = 4000;
type Space = (&'static str, &'static str, &'static str);
const ENTRY_SPACES: &[Space] = &[
    ("extension_exit.", "extension_exit", ""),
    ("extension_reading.", "extension_reading", ""),
    ("extension_upscale.manga.", "extension_upscale", "manga"),
    ("extension_upscale.video.", "extension_upscale", "video"),
    ("browse_pin.", "", ""),
];
type Fields = BTreeMap<String, Field>;
fn entry_space(name: &str) -> Option<(&'static Space, &str)> {
    ENTRY_SPACES
        .iter()
        .find_map(|space| name.strip_prefix(space.0).map(|id| (space, id)))
}
pub fn is_entry(field: &str) -> bool {
    field
        .strip_prefix("preference.")
        .is_some_and(|name| entry_space(name).is_some())
}
pub enum EntryRole {
    Map,
    PartOf(String),
    Other,
}
pub fn entry_role(field: &str) -> EntryRole {
    let name = field.strip_prefix("preference.").unwrap_or(field);
    if ENTRY_SPACES.iter().any(|space| space.1 == name) {
        return EntryRole::Map;
    }
    match entry_space(name) {
        Some(((_, map, _), _)) if !map.is_empty() => EntryRole::PartOf(format!("preference.{map}")),
        _ => EntryRole::Other,
    }
}
fn live(field: &Field) -> Option<&Value> {
    field.value.get("value").filter(|v| !v.is_null())
}
fn entries<'a>(
    fields: &'a Fields,
    prefix: &'a str,
) -> impl Iterator<Item = (&'a String, &'a Field)> {
    fields
        .range(prefix.to_string()..)
        .take_while(move |(key, _)| key.starts_with(prefix))
}
fn stored(revision: &str, value: &Value) -> Field {
    Field {
        revision: revision.into(),
        value: json!({"value": value}),
        candidates: BTreeMap::new(),
    }
}
fn part<'a>(whole: &'a Value, name: &str) -> &'a Value {
    if name.is_empty() { whole } else { &whole[name] }
}
pub fn seed_entries(fields: &mut Fields) {
    for (prefix, legacy, name) in ENTRY_SPACES.iter().filter(|space| !space.1.is_empty()) {
        let Some(old) = fields.get(&format!("preference.{legacy}")).cloned() else {
            continue;
        };
        for (id, v) in part(&old.value["value"], name)
            .as_object()
            .into_iter()
            .flatten()
        {
            fields
                .entry(format!("preference.{prefix}{id}"))
                .or_insert_with(|| stored(&old.revision, v));
        }
    }
}
pub fn entry_allowed(fields: &Fields, field: &str, value: &Value) -> bool {
    let Some((space, _)) = field.strip_prefix("preference.").and_then(entry_space) else {
        return true;
    };
    let existing = fields.get(field);
    if value["value"].is_null() || existing.is_some_and(|f| live(f).is_some()) {
        return true;
    }
    let prefix = format!("preference.{}", space.0);
    let total = entries(fields, &prefix).count();
    let alive = entries(fields, &prefix)
        .filter(|(_, f)| live(f).is_some())
        .count();
    alive < ENTRY_LIVE && (existing.is_some() || total < ENTRY_FIELDS)
}
fn whole_map(fields: &Fields, legacy: &str) -> Value {
    let collect = |prefix: &str| -> Value {
        let prefix = format!("preference.{prefix}");
        Value::Object(
            entries(fields, &prefix)
                .filter_map(|(key, f)| Some((key[prefix.len()..].to_string(), live(f)?.clone())))
                .collect(),
        )
    };
    let spaces: Vec<_> = ENTRY_SPACES
        .iter()
        .filter(|space| space.1 == legacy)
        .collect();
    if spaces[0].2.is_empty() {
        collect(spaces[0].0)
    } else {
        Value::Object(
            spaces
                .iter()
                .map(|space| (space.2.to_string(), collect(space.0)))
                .collect(),
        )
    }
}
pub fn reconcile_entries(fields: &mut Fields, field: &str, revision: &str, base: i64) -> bool {
    let Some(name) = field.strip_prefix("preference.") else {
        return false;
    };
    let legacy = if ENTRY_SPACES.iter().any(|space| space.1 == name) {
        let whole = fields[field].value["value"].clone();
        for (prefix, _, part_name) in ENTRY_SPACES.iter().filter(|space| space.1 == name) {
            let empty = Map::new();
            let map = part(&whole, part_name).as_object().unwrap_or(&empty);
            let prefix = format!("preference.{prefix}");
            let gone: Vec<String> = entries(fields, &prefix)
                .filter(|(key, f)| {
                    live(f).is_some()
                        && !map.contains_key(&key[prefix.len()..])
                        && crate::protocol::integer(&f.revision).unwrap_or(0) <= base
                })
                .map(|(key, _)| key.clone())
                .collect();
            let keep = entries(fields, &prefix).count() < ENTRY_FIELDS;
            for key in gone {
                if keep {
                    fields.insert(key, stored(revision, &Value::Null));
                } else {
                    fields.remove(&key);
                }
            }
            for (id, v) in map {
                let key = format!("{prefix}{id}");
                if fields.get(&key).and_then(live) != Some(v) {
                    fields.insert(key, stored(revision, v));
                }
            }
        }
        name
    } else if let Some(((_, legacy, _), _)) = entry_space(name)
        && !legacy.is_empty()
    {
        legacy
    } else {
        return false;
    };
    let whole = whole_map(fields, legacy);
    let key = format!("preference.{legacy}");
    let changed = fields.get(&key).and_then(live) != Some(&whole);
    if changed {
        fields.insert(key, stored(revision, &whole));
    }
    changed && legacy == name
}
fn valid_entry(space: &Space, id: &str, v: &Value) -> bool {
    let one = |v: &Value| Value::Object(Map::from_iter([(id.to_string(), v.clone())]));
    if space.1.is_empty() {
        return hex_id(id) && (v.is_null() || v == true);
    }
    source_id(id)
        && (v.is_null()
            || match space.2 {
                "" => valid_setting(space.1, &one(v)),
                "manga" => valid_setting(space.1, &json!({"manga": one(v), "video": {}})),
                _ => valid_setting(space.1, &json!({"manga": {}, "video": one(v)})),
            })
}
fn number(v: &Value, min: f64, max: f64, integer: bool) -> bool {
    v.as_f64()
        .is_some_and(|n| n >= min && n <= max && (!integer || n.fract() == 0.0))
}
fn text(v: &Value, max: usize) -> bool {
    v.as_str()
        .is_some_and(|s| s.len() <= max && !s.contains(['\0', '\r', '\n']))
}
fn one_of(v: &Value, choices: &[&str]) -> bool {
    v.as_str().is_some_and(|s| choices.contains(&s))
}
fn hex_id(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn source_id(s: &str) -> bool {
    s.parse::<i64>().is_ok_and(|n| n.to_string() == s)
}
fn by_source(v: &Value, valid: impl Fn(&Value) -> bool) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() <= 1000 && o.iter().all(|(id, v)| source_id(id) && valid(v)))
}
fn object(v: &Value, n: usize) -> bool {
    v.as_object().is_some_and(|o| o.len() == n)
}
fn valid_url(v: &Value, empty: bool, https: bool) -> bool {
    text(v, 2048)
        && v.as_str().is_some_and(|s| {
            if s.is_empty() {
                empty
            } else {
                url::Url::parse(s).is_ok_and(|u| {
                    u.host_str().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                        && (u.scheme() == "https" || (!https && u.scheme() == "http"))
                })
            }
        })
}
fn valid_client_setting(name: &str, value: &Value) -> bool {
    fn bounded(value: &Value, depth: usize, remaining: &mut usize) -> bool {
        if depth > 8 || *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        match value {
            Value::Array(items) => items.iter().all(|v| bounded(v, depth + 1, remaining)),
            Value::Object(items) => items.iter().all(|(k, v)| {
                k.len() <= 128
                    && !k.chars().any(char::is_control)
                    && bounded(v, depth + 1, remaining)
            }),
            _ => true,
        }
    }
    let key = name.strip_prefix("client.").unwrap_or("");
    !key.is_empty()
        && key.len() <= 96
        && key.as_bytes()[0].is_ascii_lowercase()
        && key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.')
        && !key.contains("..")
        && !key.ends_with('.')
        && serde_json::to_vec(value).is_ok_and(|raw| raw.len() <= 65536)
        && bounded(value, 0, &mut 4096)
}

pub fn valid_setting(name: &str, v: &Value) -> bool {
    if name.starts_with("client.e2ee.") {
        return false;
    }
    if name.starts_with("client.") {
        return valid_client_setting(name, v);
    }
    if name.starts_with("title_ocr.") || name.starts_with("title_upscale.") {
        let (group, hash) = name.split_once('.').unwrap();
        let (Some(source), Some(url)) = (v["source_key"].as_str(), v["url"].as_str()) else {
            return false;
        };
        if !object(v, 3)
            || v.get("value").is_none()
            || source.is_empty()
            || url.is_empty()
            || !text(&v["source_key"], 4096)
            || !text(&v["url"], 4096)
            || hash != hex::encode(crate::protocol::digest(format!("{source}\n{url}")))
        {
            return false;
        }
        return v["value"].is_null()
            || valid_setting(
                if group == "title_ocr" {
                    "page_translate"
                } else {
                    "download_upscale"
                },
                &v["value"],
            );
    }
    if name.starts_with("extension.") {
        return extension(name, v);
    }
    if let Some((space, id)) = entry_space(name) {
        return valid_entry(space, id, v);
    }
    match name {
        "hide_recommendations_and_related"
        | "smooth_page_transition"
        | "sni_fragmentation"
        | "ignore_certificate_errors"
        | "general.autoLibraryUpdateWifiOnly"
        | "general.doHEnabled"
        | "general.enableDiscordRpc"
        | "general.hideDiscordRpcInIncognito"
        | "general.rpcShowReadingWatchingProgress"
        | "general.rpcShowTitle"
        | "general.rpcShowCoverImage"
        | "general.showNavDoubleTapTooltip"
        | "browse.checkForExtensionUpdates"
        | "browse.autoExtensionsUpdates"
        | "browse.developerMode"
        | "browse.onlyIncludePinnedSources"
        | "browse.showNSFW"
        | "player.tvPlayerStyle"
        | "appearance.pureBlackDarkMode"
        | "appearance.useFloatingNavigationBar"
        | "appearance.themeIsDark"
        | "appearance.followSystemTheme"
        | "reader.animatePageTransitions"
        | "reader.cropBorders"
        | "reader.usePageTapZones"
        | "reader.fullScreenReader"
        | "appearance.mergeLibraryNavMobile"
        | "novel_reader.novelShowScrollPercentage"
        | "novel_reader.novelRemoveExtraParagraphSpacing"
        | "novel_reader.novelTapToScroll"
        | "reader.showPagesNumber"
        | "reader.keepScreenOnReader"
        | "reader.showPageGaps"
        | "reader.autoReadDuplicateChapters"
        | "reader.invertColors"
        | "reader.grayscale"
        | "reader.splitWidePages"
        | "reader.dualPageInvert"
        | "reader.dualPageRotateToFit"
        | "reader.dualPageRotateToFitInvert"
        | "reader.doublePageSingleFirstPage"
        | "reader.doublePageAuto"
        | "reader.landscapeZoom"
        | "reader.navigateToPan"
        | "reader.flashOnPageChange"
        | "reader.showNavigationOverlayOnStart"
        | "reader.webtoonDisableZoomOut"
        | "reader.webtoonDoubleTapZoomEnabled"
        | "player.enableAudioPitchCorrection"
        | "player.fullScreenPlayer"
        | "player.enableAniSkip"
        | "player.enableAutoSkip"
        | "player.useLibass"
        | "player.forceLandscapePlayer"
        | "player.enableGpuNext"
        | "player.useYUV420P"
        | "background_download"
        | "library.libraryShowCategoryTabs"
        | "library.libraryDownloadedChapters"
        | "library.libraryShowLanguage"
        | "library.libraryShowNumbersOfItems"
        | "library.libraryShowContinueReadingButton"
        | "library.libraryLocalSource"
        | "library.animeLibraryShowCategoryTabs"
        | "library.animeLibraryDownloadedChapters"
        | "library.animeLibraryShowLanguage"
        | "library.animeLibraryShowNumbersOfItems"
        | "library.animeLibraryShowContinueReadingButton"
        | "library.animeLibraryLocalSource"
        | "library.novelLibraryShowCategoryTabs"
        | "library.novelLibraryDownloadedChapters"
        | "library.novelLibraryShowLanguage"
        | "library.novelLibraryShowNumbersOfItems"
        | "library.novelLibraryShowContinueReadingButton"
        | "library.novelLibraryLocalSource"
        | "library.showContinueShelf"
        | "library.showSourceBadge"
        | "library.showUpdatesBadge"
        | "appearance.groupNavDestinations"
        | "appearance.tintSurfacesWithPalette"
        | "appearance.tvHomeGenreRows"
        | "general.libraryUpdateSkipCompleted"
        | "general.libraryUpdateSkipUnread"
        | "general.libraryUpdateSkipNotStarted"
        | "general.checkForAppUpdates"
        | "general.clearChapterCacheOnAppLaunch"
        | "general.updateProgressAfterReading"
        | "general.hideNotificationContent"
        | "download.downloadOnlyOnWifi"
        | "download.saveAsCBZArchive"
        | "download.deleteDownloadAfterReading"
        | "download.allowConcurrentDownloads"
        | "download.deleteBookmarkedAfterReading"
        | "download.downloadNewChapters"
        | "reader.skipReadChapters"
        | "reader.skipFilteredChapters"
        | "reader.skipDuplicateChapters"
        | "reader.splitTallImages"
        | "reader.enableCustomColorFilter"
        | "player.subtitlesOnByDefault"
        | "player.autoPlayNextEpisode"
        | "player.rememberPlayerVolume"
        | "player.rememberPlayerBrightness" => v.is_boolean(),
        "browse.layout" => {
            object(v, 4)
                && v["hideRecent"].is_boolean()
                && ["manga", "anime", "novel"].iter().all(|kind| {
                    v[*kind].as_array().is_some_and(|items| {
                        let mut seen = std::collections::HashSet::new();
                        items.len() <= 1000
                            && items.iter().all(|item| {
                                item.as_str()
                                    .is_some_and(|key| hex_id(key) && seen.insert(key))
                            })
                    })
                })
        }
        "general.customDns" => text(v, 255),
        "general.userAgent" => text(v, 2048),
        "appearance.relativeTimesTamps"
        | "reader.doubleTapAnimationSpeed"
        | "reader.zoomStartPosition"
        | "reader.flashColor"
        | "player.debandingType" => number(v, 0.0, 2.0, true),
        "appearance.flexSchemeColorIndex" => number(v, 0.0, 1000.0, true),
        "appearance.flexColorSchemeBlendLevel" => number(v, 0.0, 40.0, false),
        "appearance.appFontFamily"
        | "novel_reader.novelFontFamily"
        | "novel_reader.ttsLanguage"
        | "player.audioPreferredLanguages" => text(v, 512),
        "appearance.appUiScale" => number(v, 0.85, 1.25, false),
        "reader.defaultReaderMode" => number(v, 0.0, 6.0, true),
        "reader.scaleType" => number(v, 0.0, 5.0, true),
        "reader.readerNavigationLayout" => number(v, 0.0, 6.0, true),
        "reader.pagePreloadAmount" => number(v, 1.0, 20.0, true),
        "reader.backgroundColor" => number(v, 0.0, 3.0, true),
        "novel_reader.novelFontSize" => number(v, 8.0, 100.0, true),
        "novel_reader.novelTextAlign" => number(v, 0.0, 3.0, true),
        "novel_reader.novelReaderPadding" | "reader.webtoonSidePadding" => {
            number(v, 0.0, 50.0, true)
        }
        "novel_reader.novelReaderLineHeight" => number(v, 1.0, 3.0, false),
        "reader.readerBrightness" => number(v, -1.0, 1.0, false),
        "reader.readerContrast" | "reader.readerSaturation" => number(v, 0.0, 2.0, false),
        "novel_reader.ttsSpeechRate" => number(v, 0.1, 1.0, false),
        "novel_reader.ttsPitch" => number(v, 0.5, 2.0, false),
        "reader.tappingInversion"
        | "reader.readerHideThreshold"
        | "reader.chapterSwipeStartAction"
        | "reader.chapterSwipeEndAction" => number(v, 0.0, 3.0, true),
        "reader.flashDuration" => number(v, 50.0, 500.0, true),
        "reader.flashInterval" => number(v, 1.0, 10.0, true),
        "player.audioChannels" => number(v, 0.0, 4.0, true),
        "player.volumeBoostCap" => number(v, 0.0, 200.0, true),
        "player.markEpisodeAsSeenType" => number(v, 0.0, 100.0, true),
        "player.defaultSkipIntroLength" => number(v, 0.0, 9999.0, true),
        "player.defaultDoubleTapToSkipLength" => number(v, 1.0, 9999.0, true),
        "player.defaultPlayBackSpeed" => number(v, 0.1, 4.0, false),
        "player.aniSkipTimeoutLength" => number(v, 0.0, 60.0, true),
        "download_upscale" => one_of(
            v,
            &[
                "off",
                "anime4k",
                "waifu2x",
                "realcugan",
                "realesrgan",
                "mangajanai",
                "janaiSpan",
                "metalfx",
                "remote",
            ],
        ),
        "library.displayType" | "library.animeDisplayType" | "library.novelDisplayType" => {
            number(v, 0.0, 3.0, true)
        }
        "library.mangaGridSize" | "library.animeGridSize" | "library.novelGridSize" => {
            number(v, -1.0, 7.0, true)
        }
        "library.libraryFilterMangasDownloadType"
        | "library.libraryFilterMangasUnreadType"
        | "library.libraryFilterMangasStartedType"
        | "library.libraryFilterMangasBookMarkedType"
        | "library.libraryFilterMangasCompletedType"
        | "library.libraryFilterMangasTrackingType"
        | "library.libraryFilterAnimeDownloadType"
        | "library.libraryFilterAnimeUnreadType"
        | "library.libraryFilterAnimeStartedType"
        | "library.libraryFilterAnimeBookMarkedType"
        | "library.libraryFilterAnimeCompletedType"
        | "library.libraryFilterAnimeTrackingType"
        | "library.libraryFilterNovelDownloadType"
        | "library.libraryFilterNovelUnreadType"
        | "library.libraryFilterNovelStartedType"
        | "library.libraryFilterNovelBookMarkedType"
        | "library.libraryFilterNovelCompletedType"
        | "library.libraryFilterNovelTrackingType" => number(v, 0.0, 2.0, true),
        "download.concurrentDownloads" => number(v, 1.0, 100.0, true),
        "download.downloadDelaySeconds" => number(v, 0.0, 3600.0, true),
        "download.deleteAfterReadingSlot" => number(v, 0.0, 4.0, true),
        "download.downloadAheadWhileReading" => number(v, 0.0, 50.0, true),
        "reader.readerOrientation" => number(v, 0.0, 10.0, true),
        "reader.colorFilterBlendMode" => number(v, 0.0, 12.0, true),
        "player.playerVideoFit" => one_of(
            v,
            &[
                "fill",
                "contain",
                "cover",
                "fitWidth",
                "fitHeight",
                "none",
                "scaleDown",
            ],
        ),
        "player.audioDelayMs" => number(v, -10000.0, 10000.0, true),
        "page_translate" => {
            object(v, 4)
                && v["enabled"].is_boolean()
                && v["assistant"].is_boolean()
                && v.get("source")
                    .is_some_and(|s| s.is_null() || one_of(s, &["ja", "ko", "zh", "en"]))
                && v.get("target").is_some_and(|s| {
                    s.is_null()
                        || one_of(
                            s,
                            &[
                                "ko", "en", "ja", "zh", "es", "fr", "de", "pt", "it", "ru", "id",
                                "vi", "th", "ar",
                            ],
                        )
                })
        }
        "manga_upscale" => one_of(
            v,
            &[
                "off",
                "waifu2x",
                "anime4k",
                "realcugan",
                "realesrgan",
                "mangajanai",
                "janaiSpan",
                "illustrationjanai",
            ],
        ),
        "sync_interval" => {
            object(v, 2) && v["enabled"].is_boolean() && number(&v["minutes"], 1., 1440., true)
        }
        "library_update" => {
            object(v, 2)
                && number(&v["concurrency"], 1., 5., true)
                && number(&v["per_source"], 1., 10., true)
        }
        "reader_keys" => {
            object(v, 3)
                && v["volume_keys"].is_boolean()
                && v["invert_volume_keys"].is_boolean()
                && number(&v["scroll_pixels"], 50., 4000., true)
        }
        "remote_upscale" => {
            object(v, 6)
                && v["enabled"].is_boolean()
                && valid_url(&v["url"], true, false)
                && text(&v["token"], 512)
                && one_of(&v["format"], &["jpeg", "webp", "avif", "png"])
                && number(&v["concurrency"], 1., 10., true)
                && number(&v["mode"], 0., 6., true)
        }
        "general.autoLibraryUpdateInterval" => v
            .as_f64()
            .is_some_and(|n| [0., 12., 24., 48., 168.].contains(&n)),
        "general.doHProviderId" => number(v, 0., 11., true) || number(v, 999., 999., true),
        "general.customDohUrl" => valid_url(v, true, true),
        "general.cfProxyUrl" => valid_url(v, true, false),
        "general.algorithmWeights" => {
            object(v, 4)
                && ["genre", "setting", "synopsis", "theme"]
                    .iter()
                    .all(|k| number(&v[k], 0., 100., true))
        }
        "browse.mangaExtensionsRepo"
        | "browse.animeExtensionsRepo"
        | "browse.novelExtensionsRepo" => v.as_array().is_some_and(|l| {
            l.len() <= 100
                && l.iter().all(|v| {
                    object(v, 4)
                        && text(&v["name"], 512)
                        && text(&v["website"], 2048)
                        && valid_url(&v["jsonUrl"], false, false)
                        && v["hidden"].is_boolean()
                })
        }),
        "appearance.dateFormat" => one_of(
            v,
            &[
                "M/d/y",
                "MM/dd/yy",
                "dd/MM/yy",
                "yyyy-MM-dd",
                "dd MMM yyyy",
                "MMM dd, yyyy",
            ],
        ),
        "appearance.navigationOrder" | "appearance.hideItems" => v.as_array().is_some_and(|l| {
            l.len() <= 8
                && l.iter().enumerate().all(|(i, v)| {
                    one_of(
                        v,
                        &[
                            "/MangaLibrary",
                            "/AnimeLibrary",
                            "/NovelLibrary",
                            "/updates",
                            "/history",
                            "/browse",
                            "/more",
                            "/trackerLibrary",
                        ],
                    ) && !l[..i].contains(v)
                        && (name != "appearance.hideItems" || v != "/more")
                })
        }),
        "novel_reader.novelReaderTheme" | "novel_reader.novelReaderTextColor" => {
            v.as_str().is_some_and(|s| {
                s.len() == 7
                    && s.starts_with('#')
                    && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
            })
        }
        "player.defaultSubtitleLang" | "appearance.locale" => {
            object(v, 2)
                && v["languageCode"].as_str().is_some_and(|s| {
                    (2..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
                })
                && v.get("countryCode").is_some_and(|c| {
                    c.is_null()
                        || c.as_str().is_some_and(|s| {
                            s.len() <= 8 && s.bytes().all(|b| b.is_ascii_alphanumeric())
                        })
                })
        }
        "player.hwdecMode" => one_of(
            v,
            &[
                "no",
                "auto",
                "d3d11va",
                "d3d11va-copy",
                "videotoolbox",
                "videotoolbox-copy",
                "nvdec",
                "nvdec-copy",
                "mediacodec",
                "mediacodec-copy",
                "crystalhd",
            ],
        ),
        "player.enableHardwareAcceleration" | "appearance.tvHomeStyle" => {
            v.is_boolean() || v == "auto"
        }
        "player.playerSubtitleSettings" => {
            object(v, 16)
                && v.as_object()
                    .unwrap()
                    .iter()
                    .all(|(k, v)| match k.as_str() {
                        "useBold" | "useItalic" | "overrideAssSubtitles" => v.is_boolean(),
                        "fontSize" => number(v, 1., 199., true),
                        "textColorA" | "textColorR" | "textColorG" | "textColorB"
                        | "borderColorA" | "borderColorR" | "borderColorG" | "borderColorB"
                        | "backgroundColorA" | "backgroundColorR" | "backgroundColorG"
                        | "backgroundColorB" => number(v, 0., 255., true),
                        _ => false,
                    })
        }
        "extension_upscale" => {
            object(v, 2)
                && by_source(&v["manga"], |v| valid_setting("download_upscale", v))
                && by_source(&v["video"], |v| one_of(v, VIDEO_UPSCALE))
        }
        "extension_reading" => by_source(v, |v| {
            one_of(
                v,
                &[
                    "vertical",
                    "ltr",
                    "rtl",
                    "verticalContinuous",
                    "webtoon",
                    "horizontalContinuous",
                    "horizontalContinuousRTL",
                ],
            )
        }),
        "extension_exit" => by_source(v, |v| {
            v.as_str().is_some_and(|s| {
                s == "assistant"
                    || s.strip_prefix("node:").is_some_and(|n| {
                        !n.is_empty() && n.len() <= 100 && !n.chars().any(char::is_control)
                    })
            })
        }),
        "upscale_options" => {
            let neural = v.get("neural_engine");
            (if neural.is_some() {
                object(v, 7)
            } else {
                object(v, 6)
            }) && neural.is_none_or(Value::is_boolean)
                && ["fit_resize", "label", "downloadLabel", "queue"]
                    .iter()
                    .all(|k| v[k].is_boolean())
                && number(&v["prefetch"], 0., 10., true)
                && number(&v["max_pixels"], 250000., 64000000., true)
        }
        "video_enhance" => {
            object(v, 3)
                && one_of(
                    &v["interpolation"],
                    &["off", "vtFrameInterpolation", "rife", "framerate"],
                )
                && one_of(&v["upscale"], VIDEO_UPSCALE)
                && v["overlay"].is_boolean()
        }
        "novel_defaults" => object(v, 1) && v["ltr_by_default"].is_boolean(),
        "installed_extensions" => v
            .as_array()
            .is_some_and(|l| l.len() <= 1000 && l.iter().all(source)),
        "installed_extension_versions" => v.as_object().is_some_and(|m| {
            m.len() <= 1000
                && m.iter()
                    .all(|(k, ver)| source(&Value::String(k.clone())) && version(ver))
        }),
        "library.sortLibraryManga" | "library.sortLibraryAnime" | "library.sortLibraryNovel" => {
            object(v, 2) && number(&v["index"], 0., 6., true) && v["reverse"].is_boolean()
        }
        "reader.customColorFilter" => {
            object(v, 4)
                && ["a", "r", "g", "b"]
                    .iter()
                    .all(|k| number(&v[k], 0., 255., true))
        }
        "player.playerVideoFilters" => v
            .as_array()
            .is_some_and(|l| l.len() == 5 && l.iter().all(|v| number(v, -100., 100., true))),
        _ => false,
    }
}
fn version(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() <= 32
            && s.split('.').count() <= 4
            && s.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}
fn source(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() <= 4096 && serde_json::from_str::<Vec<String>>(s).is_ok_and(|l| l.len() == 5)
    })
}
fn extension(name: &str, v: &Value) -> bool {
    let suffix = &name[10..];
    let text = |v: &Value, max| {
        v.as_str()
            .is_some_and(|s| s.len() <= max && !s.contains('\0'))
    };
    if !hex_id(suffix)
        || !object(v, 4)
        || !text(&v["source"], 4096)
        || !source(&v["source"])
        || !text(&v["key"], 512)
        || v["key"] == ""
    {
        return false;
    }
    match v["type"].as_str() {
        Some("check" | "switch") => v["value"].is_boolean(),
        Some("text" | "list") => text(&v["value"], 16384),
        Some("multi") => v["value"]
            .as_array()
            .is_some_and(|l| l.len() <= 100 && l.iter().all(|v| text(v, 1024))),
        _ => false,
    }
}

#[cfg(test)]
mod extension_upscale_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn validates_extension_upscale_and_both_edges() {
        for value in [
            json!({"manga": {}, "video": {}}),
            json!({"manga": {"42": "remote"}, "video": {"-9": "metalFx"}}),
        ] {
            assert!(valid_setting("extension_upscale", &value));
        }
        for value in [
            json!({}),
            json!({"manga": {}, "video": {"01": "off"}}),
            json!({"manga": {"42": "metalFx"}, "video": {}}),
            json!({"manga": {}, "video": {"9": "remote"}}),
            json!({"manga": {}, "video": {}, "extra": {}}),
        ] {
            assert!(!valid_setting("extension_upscale", &value));
        }
        assert!(valid_setting("reader.readerNavigationLayout", &json!(6)));
        assert!(!valid_setting("reader.readerNavigationLayout", &json!(7)));
        assert!(!valid_setting("reader.scaleType", &json!(6)));
    }

    #[test]
    fn video_upscale_takes_every_released_name() {
        for name in ["off", "videoToolbox", "metalFx", "anime4k", "artcnn", "fsr"] {
            assert!(valid_setting(
                "video_enhance",
                &json!({"interpolation": "off", "upscale": name, "overlay": false})
            ));
            assert!(valid_setting(
                "extension_upscale",
                &json!({"manga": {}, "video": {"7": name}})
            ));
        }
        assert!(!valid_setting(
            "video_enhance",
            &json!({"interpolation": "off", "upscale": "fsr2", "overlay": false})
        ));
    }

    #[test]
    fn local_span_selection_is_valid_without_device_install_state() {
        assert!(valid_setting("manga_upscale", &json!("janaiSpan")));
        let key = format!(
            "title_upscale.{}",
            hex::encode(crate::protocol::digest("source\n/work/1"))
        );
        assert!(valid_setting(
            &key,
            &json!({"source_key":"source","url":"/work/1","value":"janaiSpan"})
        ));
        assert!(valid_setting("download_upscale", &json!("janaiSpan")));
        assert!(valid_setting(
            "extension_upscale",
            &json!({"manga": {"42": "janaiSpan"}, "video": {}})
        ));
    }

    #[test]
    fn installed_extension_versions_map_identities_to_dotted_versions() {
        let identity = json!([
            "javascript",
            "https://r.example/index.json",
            "1",
            "ko",
            "novel"
        ])
        .to_string();
        assert!(valid_setting("installed_extension_versions", &json!({})));
        assert!(valid_setting(
            "installed_extension_versions",
            &json!({identity.clone(): "1.0.3"})
        ));
        assert!(!valid_setting(
            "installed_extension_versions",
            &json!({identity.clone(): "1.0.3-beta"})
        ));
        assert!(!valid_setting(
            "installed_extension_versions",
            &json!({identity.clone(): 103})
        ));
        assert!(!valid_setting(
            "installed_extension_versions",
            &json!({"not json": "1.0.0"})
        ));
        assert!(!valid_setting(
            "installed_extension_versions",
            &json!([identity])
        ));
    }

    #[test]
    fn extension_exit_maps_source_ids_to_assistant_or_named_node() {
        for value in [
            json!({}),
            json!({"42": "assistant", "-9": "node:home"}),
            json!({"42": format!("node:{}", "a".repeat(100))}),
        ] {
            assert!(valid_setting("extension_exit", &value), "{value}");
        }
        for value in [
            json!(null),
            json!([]),
            json!({"42": "node:"}),
            json!({"42": "direct"}),
            json!({"42": true}),
            json!({"42": "node:a\nb"}),
            json!({"42": format!("node:{}", "a".repeat(101))}),
            json!({"01": "assistant"}),
            json!({"x": "assistant"}),
            json!({"42": {"config": "[Interface]"}}),
        ] {
            assert!(!valid_setting("extension_exit", &value), "{value}");
        }
        let many: serde_json::Map<String, Value> = (0..1001)
            .map(|i| (i.to_string(), json!("assistant")))
            .collect();
        assert!(!valid_setting("extension_exit", &Value::Object(many)));
    }

    #[test]
    fn upscale_options_accept_an_optional_neural_engine_flag() {
        let base = json!({"fit_resize": true, "label": false, "downloadLabel": true, "queue": false, "prefetch": 3, "max_pixels": 2000000});
        assert!(valid_setting("upscale_options", &base));
        let mut with = base.clone();
        with["neural_engine"] = json!(true);
        assert!(valid_setting("upscale_options", &with));
        with["neural_engine"] = json!("on");
        assert!(!valid_setting("upscale_options", &with));
        let mut extra = base.clone();
        extra["other"] = json!(true);
        assert!(!valid_setting("upscale_options", &extra));
    }
}

#[cfg(test)]
mod client_settings_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bounded_future_settings_do_not_change_legacy_validation() {
        for value in [
            json!(true),
            json!(null),
            json!({"mode": "future", "items": [1, 2]}),
        ] {
            assert!(valid_setting("client.future_setting", &value));
        }
        for name in [
            "client.",
            "client.Upper",
            "client.a..b",
            "client.a.",
            "client.a/b",
            "client.한글",
        ] {
            assert!(!valid_setting(name, &json!(true)));
        }
        assert!(!valid_setting(
            &format!("client.{}", "a".repeat(97)),
            &json!(true)
        ));
        assert!(!valid_setting("client.future", &json!("a".repeat(65536))));
        assert!(!valid_setting("client.future", &json!(vec![0; 4096])));
        assert!(!valid_setting("client.future", &json!({"bad\nkey": true})));
        let mut deep = json!(false);
        for _ in 0..9 {
            deep = json!([deep]);
        }
        assert!(!valid_setting("client.future", &deep));
        assert!(!crate::value::valid_value(
            "settings",
            "preference.client.future",
            &json!({"other": true})
        ));
        assert!(crate::value::valid_value(
            "settings",
            "preference.client.future",
            &json!({"value": null})
        ));
        assert!(!valid_setting("unknown_setting", &json!(true)));
        assert!(!valid_setting("reader.readerNavigationLayout", &json!(7)));
        assert!(!valid_setting(
            "hide_recommendations_and_related",
            &json!("true")
        ));
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    fn value<'a>(fields: &'a Fields, name: &str) -> &'a Value {
        &fields[&format!("preference.{name}")].value["value"]
    }
    fn set_from(fields: &mut Fields, name: &str, v: Value, revision: &str, base: i64) -> bool {
        let field = format!("preference.{name}");
        seed_entries(fields);
        if !valid_setting(name, &v) || !entry_allowed(fields, &field, &json!({"value": v})) {
            return false;
        }
        fields.insert(field.clone(), stored(revision, &v));
        assert_eq!(
            reconcile_entries(fields, &field, revision, base),
            entry_space(name).is_none() && value(fields, name) != &v
        );
        true
    }
    fn set(fields: &mut Fields, name: &str, v: Value, revision: &str) -> bool {
        set_from(fields, name, v, revision, i64::MAX)
    }

    #[test]
    fn a_stale_whole_map_only_removes_entries_it_had_seen() {
        let mut fields = Fields::new();
        assert!(set(
            &mut fields,
            "extension_exit",
            json!({"1": "assistant", "2": "node:a"}),
            "1"
        ));
        assert!(set(&mut fields, "extension_exit.3", json!("node:b"), "2"));
        assert!(set(&mut fields, "extension_exit.4", json!("node:c"), "3"));
        assert!(set_from(
            &mut fields,
            "extension_exit",
            json!({"1": "node:old", "9": "node:d"}),
            "4",
            1
        ));
        assert!(value(&fields, "extension_exit.2").is_null());
        assert_eq!(
            value(&fields, "extension_exit"),
            &json!({"1": "node:old", "3": "node:b", "4": "node:c", "9": "node:d"})
        );
        assert_eq!(fields["preference.extension_exit.3"].revision, "2");
        assert!(set(&mut fields, "extension_exit.5", json!("node:e"), "5"));
        assert!(set_from(
            &mut fields,
            "extension_exit",
            json!({"1": "node:old", "3": "node:b", "4": "node:c"}),
            "6",
            4
        ));
        assert_eq!(
            value(&fields, "extension_exit"),
            &json!({"1": "node:old", "3": "node:b", "4": "node:c", "5": "node:e"})
        );
        assert!(value(&fields, "extension_exit.9").is_null());
        assert!(set_from(
            &mut fields,
            "extension_upscale",
            json!({"manga": {"7": "remote"}, "video": {}}),
            "7",
            0
        ));
        assert!(set(
            &mut fields,
            "extension_upscale.video.8",
            json!("off"),
            "8"
        ));
        assert!(set_from(
            &mut fields,
            "extension_upscale",
            json!({"manga": {}, "video": {}}),
            "9",
            7
        ));
        assert_eq!(
            value(&fields, "extension_upscale"),
            &json!({"manga": {}, "video": {"8": "off"}})
        );
    }

    #[test]
    fn entry_names_and_values_follow_the_whole_map_rules() {
        let pin = format!("browse_pin.{}", "a".repeat(64));
        for (name, v) in [
            ("extension_exit.42", json!("assistant")),
            ("extension_exit.-9", json!("node:home")),
            ("extension_exit.42", json!(null)),
            ("extension_reading.42", json!("webtoon")),
            ("extension_upscale.manga.42", json!("remote")),
            ("extension_upscale.video.42", json!("metalFx")),
            ("extension_upscale.video.42", json!(null)),
            (pin.as_str(), json!(true)),
            (pin.as_str(), json!(null)),
        ] {
            assert!(valid_setting(name, &v), "{name} {v}");
        }
        let short = format!("browse_pin.{}", "a".repeat(63));
        let upper = format!("browse_pin.{}", "A".repeat(64));
        for (name, v) in [
            ("extension_exit.42", json!("direct")),
            ("extension_exit.042", json!("assistant")),
            ("extension_exit.042", json!(null)),
            ("extension_exit.x", json!(null)),
            ("extension_exit.", json!("assistant")),
            ("extension_exit.42", json!({"42": "assistant"})),
            ("extension_reading.42", json!("sideways")),
            ("extension_upscale.42", json!("remote")),
            ("extension_upscale.manga.42", json!("metalFx")),
            ("extension_upscale.video.42", json!("remote")),
            ("extension_upscale.audio.42", json!("off")),
            (pin.as_str(), json!(false)),
            (pin.as_str(), json!(1)),
            (short.as_str(), json!(true)),
            (upper.as_str(), json!(true)),
            ("browse_pin.42", json!(true)),
        ] {
            assert!(!valid_setting(name, &v), "{name} {v}");
        }
    }

    #[test]
    fn whole_map_and_entries_stay_equal_in_both_directions() {
        let mut fields = Fields::new();
        assert!(set(
            &mut fields,
            "extension_exit",
            json!({"1": "assistant", "2": "node:a"}),
            "1"
        ));
        assert_eq!(value(&fields, "extension_exit.1"), "assistant");
        assert!(set(&mut fields, "extension_exit.3", json!("node:b"), "2"));
        assert!(set(&mut fields, "extension_exit.1", json!(null), "3"));
        assert_eq!(
            value(&fields, "extension_exit"),
            &json!({"2": "node:a", "3": "node:b"})
        );
        assert_eq!(fields["preference.extension_exit"].revision, "3");
        assert!(set(
            &mut fields,
            "extension_exit",
            json!({"3": "assistant", "9": "node:c"}),
            "4"
        ));
        assert!(value(&fields, "extension_exit.1").is_null());
        assert!(value(&fields, "extension_exit.2").is_null());
        assert_eq!(fields["preference.extension_exit.2"].revision, "4");
        assert_eq!(value(&fields, "extension_exit.3"), "assistant");
        assert_eq!(value(&fields, "extension_exit.9"), "node:c");

        assert!(set(
            &mut fields,
            "extension_upscale.manga.7",
            json!("remote"),
            "5"
        ));
        assert!(set(
            &mut fields,
            "extension_upscale.video.7",
            json!("anime4k"),
            "6"
        ));
        assert_eq!(
            value(&fields, "extension_upscale"),
            &json!({"manga": {"7": "remote"}, "video": {"7": "anime4k"}})
        );
        assert!(set(
            &mut fields,
            "extension_upscale",
            json!({"manga": {}, "video": {"8": "off"}}),
            "7"
        ));
        assert!(value(&fields, "extension_upscale.manga.7").is_null());
        assert!(value(&fields, "extension_upscale.video.7").is_null());
        assert_eq!(value(&fields, "extension_upscale.video.8"), "off");

        let pin = format!("browse_pin.{}", "b".repeat(64));
        assert!(set(&mut fields, &pin, json!(true), "8"));
        assert!(!fields.contains_key("preference.browse_pin"));
    }

    #[test]
    fn a_whole_map_from_before_the_upgrade_seeds_entries_once() {
        let mut fields = Fields::new();
        fields.insert(
            "preference.extension_reading".into(),
            stored("5", &json!({"1": "ltr", "2": "rtl"})),
        );
        assert!(set(&mut fields, "extension_reading.2", json!(null), "6"));
        assert_eq!(value(&fields, "extension_reading.1"), "ltr");
        assert_eq!(fields["preference.extension_reading.1"].revision, "5");
        assert_eq!(value(&fields, "extension_reading"), &json!({"1": "ltr"}));
        seed_entries(&mut fields);
        assert!(value(&fields, "extension_reading.2").is_null());
    }

    #[test]
    fn entry_counts_are_bounded() {
        let mut fields = Fields::new();
        for i in 0..ENTRY_LIVE {
            assert!(set(
                &mut fields,
                &format!("extension_exit.{i}"),
                json!("assistant"),
                "1"
            ));
        }
        assert!(!set(
            &mut fields,
            "extension_exit.5000",
            json!("assistant"),
            "2"
        ));
        assert!(set(&mut fields, "extension_exit.7", json!("node:a"), "2"));
        assert!(set(
            &mut fields,
            "extension_reading.5000",
            json!("ltr"),
            "2"
        ));
        assert!(set(&mut fields, "extension_exit.7", json!(null), "3"));
        assert!(set(
            &mut fields,
            "extension_exit.5000",
            json!("assistant"),
            "4"
        ));
        assert_eq!(
            value(&fields, "extension_exit").as_object().unwrap().len(),
            ENTRY_LIVE
        );

        let mut fields = Fields::new();
        for i in 0..ENTRY_FIELDS {
            fields.insert(
                format!("preference.extension_exit.{i}"),
                stored("1", &Value::Null),
            );
        }
        assert!(!set(
            &mut fields,
            "extension_exit.9000",
            json!("assistant"),
            "2"
        ));
        assert!(set(
            &mut fields,
            "extension_exit.1",
            json!("assistant"),
            "2"
        ));
        assert!(set(&mut fields, "extension_exit", json!({}), "3"));
        assert!(!fields.contains_key("preference.extension_exit.1"));
    }
}
