//! The artist fields a track is sent with in place of its artist tags. The
//! caller chooses them; this crate only sends them, and checks against them,
//! wherever a source's tags are projected.

/// What a track's artist fields are sent as. They stand in for the file's
/// artist, sort artist, album artist and sort album artist tags wherever its
/// tags are projected, so the insert, the planner and every check agree.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credits {
    /// Every artist the track names, as one text.
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_artist: Option<String>,
    /// The album artist sent, when there is one to send. Without one the
    /// phone files the track under `artist`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_album_artist: Option<String>,
}

impl Credits {
    /// Empty artist credits: an explicit credit override with no artist name.
    pub fn empty() -> Self {
        Self {
            artist: String::new(),
            sort_artist: None,
            album_artist: None,
            sort_album_artist: None,
        }
    }

    /// The name the phone files the track under: its album artist, else its
    /// artist.
    pub fn filed_under(&self) -> &str {
        self.album_artist.as_deref().unwrap_or(&self.artist)
    }
}

/// The four artist fields a source is projected with.
pub(crate) struct ArtistFields<T> {
    pub artist: Option<T>,
    pub sort_artist: Option<T>,
    pub album_artist: Option<T>,
    pub sort_album_artist: Option<T>,
}

impl<T> ArtistFields<T> {
    /// The fields of the chosen `credits`, each checked by `chosen`, or
    /// without credits those of the tags (artist, sort artist, album artist
    /// and sort album artist values), each read by `tagged`. Both are given
    /// the field's name for their refusals.
    pub(crate) fn of<'a>(
        credits: Option<&'a Credits>,
        tags: [&'a [String]; 4],
        mut chosen: impl FnMut(Option<&'a str>, &str) -> anyhow::Result<Option<T>>,
        mut tagged: impl FnMut(&'a [String], &str) -> anyhow::Result<Option<T>>,
    ) -> anyhow::Result<Self> {
        let [artist, sort_artist, album_artist, sort_album_artist] = tags;
        Ok(match credits {
            Some(c) => Self {
                artist: chosen(Some(&c.artist), "artist")?,
                sort_artist: chosen(c.sort_artist.as_deref(), "sort artist")?,
                album_artist: chosen(c.album_artist.as_deref(), "album artist")?,
                sort_album_artist: chosen(c.sort_album_artist.as_deref(), "sort album artist")?,
            },
            None => Self {
                artist: tagged(artist, "artist")?,
                sort_artist: tagged(sort_artist, "sort artist")?,
                album_artist: tagged(album_artist, "album artist")?,
                sort_album_artist: tagged(sort_album_artist, "sort album artist")?,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Credits;

    #[test]
    fn credits_read_and_write_as_json() {
        let credits = Credits {
            artist: "Zq Main; Zq Guest".into(),
            sort_artist: None,
            album_artist: Some("Zq Main".into()),
            sort_album_artist: None,
        };
        let json = serde_json::to_value(&credits).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"artist": "Zq Main; Zq Guest", "album_artist": "Zq Main"})
        );
        assert_eq!(serde_json::from_value::<Credits>(json).unwrap(), credits);
        assert!(
            serde_json::from_value::<Credits>(serde_json::json!({"artist": "A", "extra": 1}))
                .is_err()
        );
        assert_eq!(credits.filed_under(), "Zq Main");
        assert_eq!(
            Credits {
                album_artist: None,
                ..credits
            }
            .filed_under(),
            "Zq Main; Zq Guest"
        );
    }
}
