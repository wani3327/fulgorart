use std::collections::HashMap;

use axum::http::{StatusCode, Uri};
use fulgorart_db::{ArtistSource, Db};
use serde::Serialize;

#[derive(Serialize)]
pub struct Artist {
    name: String,
    site: String,
    url: Option<String>,
}

pub async fn profiles(db: &Db, ids: &[i64]) -> Result<HashMap<i64, Artist>, StatusCode> {
    let rows = db.artist_sources(ids).await.map_err(crate::internal)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let site = match row.source_type.to_ascii_lowercase().as_str() {
                "x" | "twitter" => "X",
                "pixiv" => "Pixiv",
                "fanbox" => "FANBOX",
                _ => &row.source_type,
            }
            .to_owned();
            let url = profile_url(&row);
            (
                row.id,
                Artist {
                    name: row.name,
                    site,
                    url,
                },
            )
        })
        .collect())
}

pub async fn get(db: &Db, id: Option<i64>) -> Result<Option<Artist>, StatusCode> {
    let Some(id) = id else { return Ok(None) };
    Ok(profiles(db, &[id]).await?.remove(&id))
}

fn profile_url(row: &ArtistSource) -> Option<String> {
    // author.url is the imported profile page. author.profile_url can be an avatar.
    if let Some(url) = row.url.as_deref().map(str::trim) {
        if let Ok(uri) = url.parse::<Uri>() {
            if matches!(uri.scheme_str(), Some("http" | "https")) && uri.host().is_some() {
                return Some(url.into());
            }
        }
    }
    let id = row.source_author_id.as_str();
    let numeric = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
    match row.source_type.to_ascii_lowercase().as_str() {
        "pixiv" if numeric => Some(format!("https://www.pixiv.net/users/{id}")),
        "x" | "twitter" if numeric => Some(format!("https://x.com/i/user/{id}")),
        "x" | "twitter" => {
            let handle = id.trim_start_matches('@');
            ((1..=15).contains(&handle.len())
                && handle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .then(|| format!("https://x.com/{handle}"))
        }
        "fanbox" => {
            let (profile, _) = row.fanbox_post.as_deref()?.split_once("/posts/")?;
            let handle = profile.strip_prefix("https://www.fanbox.cc/@")?;
            (!handle.is_empty()
                && handle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
            .then(|| profile.into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fulgorart_db::{GalleryImportAuthorArgs, GalleryImportPostArgs};

    #[tokio::test]
    async fn resolves_imported_profiles_and_legacy_artist_ids() -> anyhow::Result<()> {
        let db = Db::connect(std::path::Path::new(":memory:")).await?;
        let mut ids = Vec::new();
        for (source, id, url, expected) in [
            ("pixiv", "42", None, Some("https://www.pixiv.net/users/42")),
            (
                "x",
                "57",
                Some("https://x.com/artist"),
                Some("https://x.com/artist"),
            ),
            ("twitter", "123", None, Some("https://x.com/i/user/123")),
            ("twitter", "@art_1", None, Some("https://x.com/art_1")),
            (
                "other",
                "12",
                Some("https://example.org/users/12"),
                Some("https://example.org/users/12"),
            ),
            ("other", "13", Some("javascript:alert(1)"), None),
            ("other", "14", Some("//example.org/users/14"), None),
            ("pixiv", "../bad", None, None),
            ("x", "bad/handle", None, None),
        ] {
            let author = db
                .upsert_author_with_profile(
                    source,
                    id,
                    None,
                    url,
                    Some("https://example.org/avatar.png"),
                )
                .await?;
            ids.push((author.id, expected));
        }
        let artists = profiles(&db, &ids.iter().map(|&(id, _)| id).collect::<Vec<_>>())
            .await
            .unwrap();
        for (id, expected) in ids {
            assert_eq!(artists[&id].url.as_deref(), expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn fanbox_uses_creator_handle_from_the_artists_post() -> anyhow::Result<()> {
        let db = Db::connect(std::path::Path::new(":memory:")).await?;
        let post = db
            .insert_post(
                &GalleryImportPostArgs {
                    source_type: "fanbox",
                    source_post_id: "202",
                    source_post_url: "https://www.fanbox.cc/@test-creator/posts/202",
                    uploaded_at: None,
                    title: None,
                    caption: None,
                    raw_json: None,
                },
                Some(&GalleryImportAuthorArgs {
                    source_author_id: "777",
                    name: Some("Test"),
                    url: None,
                    profile_url: None,
                }),
            )
            .await?;
        let artist = get(&db, post.author_id).await.unwrap().unwrap();
        assert_eq!(
            artist.url.as_deref(),
            Some("https://www.fanbox.cc/@test-creator")
        );
        assert_eq!(artist.site, "FANBOX");
        Ok(())
    }
}
