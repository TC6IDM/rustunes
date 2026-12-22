use super::*;

fn names(values: &[&str]) -> Vec<String> {
    split(values, DEFAULT_SEPARATOR)
}

#[test]
fn separators_count_only_when_whitespace_touches_them() {
    for (credit, expected) in [
        ("Main; Guest", vec!["Main", "Guest"]),
        ("Main ;Guest", vec!["Main", "Guest"]),
        ("Main / Guest", vec!["Main", "Guest"]),
        ("Main & Guest", vec!["Main", "Guest"]),
        ("Main &Guest", vec!["Main", "Guest"]),
        ("Main& Guest", vec!["Main", "Guest"]),
        ("Main feat. Guest", vec!["Main", "Guest"]),
        ("Main FEAT. Guest", vec!["Main", "Guest"]),
        ("Main ft.Guest", vec!["Main", "Guest"]),
        ("Main feat Guest", vec!["Main", "Guest"]),
        ("Main Ft Guest", vec!["Main", "Guest"]),
        ("Main featuring Guest", vec!["Main", "Guest"]),
        ("Main x Guest", vec!["Main", "Guest"]),
        (
            "Main; Guest A & Guest B",
            vec!["Main", "Guest A", "Guest B"],
        ),
        // Never split: no whitespace at the separator, an uppercase X, a
        // credit word inside a name.
        ("Zq/Ac", vec!["Zq/Ac"]),
        ("Zq Qx 7/9", vec!["Zq Qx 7/9"]),
        ("Zq&Co", vec!["Zq&Co"]),
        ("Main X Guest", vec!["Main X Guest"]),
        ("Featherweight", vec!["Featherweight"]),
        ("Main Ftw", vec!["Main Ftw"]),
        ("Main, Guest", vec!["Main, Guest"]),
        ("Main feat", vec!["Main feat"]),
    ] {
        assert_eq!(names(&[credit]), expected, "{credit:?}");
    }
}

#[test]
fn bracketed_credits_are_unwrapped() {
    for (credit, expected) in [
        ("Main (feat. Guest)", vec!["Main", "Guest"]),
        ("Main (ft.Guest)", vec!["Main", "Guest"]),
        ("Main (feat.Guest)", vec!["Main", "Guest"]),
        ("Main [ft.Guest]", vec!["Main", "Guest"]),
        ("Main ( ft.Guest)", vec!["Main", "Guest"]),
        (
            "Main [ft. Guest A & Guest B]",
            vec!["Main", "Guest A", "Guest B"],
        ),
        ("Main ( featuring Guest )", vec!["Main", "Guest"]),
        ("Main (Ft Guest) & Other", vec!["Main", "Guest", "Other"]),
        // Not a credit: the bracket stays part of the name.
        ("Main (Live)", vec!["Main (Live)"]),
        ("Main(feat. Guest)", vec!["Main(feat. Guest)"]),
        ("Main (feat. )", vec!["Main (feat. )"]),
        ("Main (feat.  )", vec!["Main"]),
    ] {
        assert_eq!(names(&[credit]), expected, "{credit:?}");
    }
}

#[test]
fn credit_words_split_after_separators_while_x_still_needs_spaces() {
    for (separator, input, expected) in [
        (", ", &["Zq A, feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A, (feat. Zq B)"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A, ft.Zq B"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A, ft Zq B"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A, feat Zq B"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A, featuring Zq B"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A; feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A; (feat. Zq B)"][..], vec!["Zq A", "Zq B"]),
        (", ", &["Zq A; feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A & feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A / feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A & (feat. Zq B)"][..], vec!["Zq A", "Zq B"]),
        ("; ", &["Zq A", "feat. Zq B"][..], vec!["Zq A", "Zq B"]),
        // A lowercase `x` still needs spaces on both sides, so a separator
        // immediately before `x` does not turn it into a split.
        ("; ", &["Zq A; x-ray"][..], vec!["Zq A", "x-ray"]),
        ("; ", &["Zq A; x Zq B"][..], vec!["Zq A", "x Zq B"]),
        ("; ", &["Zq A & x Zq B"][..], vec!["Zq A", "x Zq B"]),
        // Credit words inside another word are never split.
        ("; ", &["Zq Defeat. Zq B"][..], vec!["Zq Defeat. Zq B"]),
    ] {
        assert_eq!(
            split(input, separator),
            expected,
            "separator={separator:?} input={input:?}"
        );
    }
}

#[test]
fn names_are_trimmed_and_listed_once() {
    assert_eq!(
        names(&[" Main ;  Guest,; main ; GUEST ; Other\t"]),
        ["Main", "Guest", "Other"]
    );
    assert_eq!(names(&["Main & ", " & Guest"]), ["Main", "Guest"]);
    // Several values of one field read as one credit; blank values are none.
    assert_eq!(names(&["Main", "", "  ", "Guest; Main"]), ["Main", "Guest"]);
    assert!(names(&[" ", ""]).is_empty());
    assert!(names(&[]).is_empty());
    // Case only, character by character: no fuller folding such as ß to ss.
    assert_eq!(
        names(&["Zq Straße; ZQ STRASSE; zq straße"]),
        ["Zq Straße", "ZQ STRASSE"]
    );
}

fn credit<S: AsRef<str>>(values: &[S], separator: &str) -> Option<String> {
    let names = split(values, separator);
    (!names.is_empty()).then(|| join(&names, separator))
}

#[test]
fn a_joined_credit_splits_back_into_its_names() {
    for separator in [
        "; ", " & ", " / ", ", ", " + ", " | ", "; ;", " &+ ", " ;- ", " +; ", " - ",
    ] {
        assert_eq!(separator_problem(separator), None, "{separator:?}");
        let parts = split(&["Main feat. Guest A & Guest B"], separator);
        assert_eq!(parts, ["Main", "Guest A", "Guest B"], "{separator:?}");
        let joined = join(&parts, separator);
        assert_eq!(split(&[joined.as_str()], separator), parts, "{separator:?}");
        assert_eq!(credit(&[joined.as_str()], separator), Some(joined));
    }
    // Bracketed credits are unwrapped before splitting on a custom separator,
    // so a custom separator inside the brackets does not leave a trailing ')'.
    assert_eq!(
        split(&["Main (feat. Guest A - Guest B)"], " - "),
        ["Main", "Guest A", "Guest B"]
    );
    // A comma separates names only when it is the configured separator.
    assert_eq!(split(&["Main, Guest"], ", "), ["Main", "Guest"]);
    assert_eq!(credit(&["Main & Guest"], "; ").unwrap(), "Main; Guest");
    assert_eq!(credit::<&str>(&[], "; "), None);
}

#[test]
fn separators_are_checked() {
    for usable in ["; ", ", ", " & ", " / ", " + ", " | ", "; ;", " · "] {
        assert_eq!(separator_problem(usable), None, "{usable:?}");
    }
    for (unusable, problem) in [
        ("", "the separator is empty"),
        ("   ", "the separator has only spaces"),
        (";\n", "the separator contains a control character"),
        (";\t", "the separator contains a control character"),
        ("and", "the separator has a letter or a digit"),
        (" and ", "the separator has a letter or a digit"),
        (" x ", "the separator has a letter or a digit"),
        (" 2 ", "the separator has a letter or a digit"),
        ("/", "the separator has no space"),
        (";", "the separator has no space"),
    ] {
        assert_eq!(separator_problem(unusable), Some(problem), "{unusable:?}");
    }
    // What an unusable separator would do: split inside names.
    assert_eq!(
        split(&["Zq Sander; Zq Land Man"], "and"),
        ["Zq S", "er", "Zq L", "Man"]
    );
    assert_eq!(split(&["Zq/Zr"], "/"), ["Zq", "Zr"]);
    assert_eq!(split(&["Zq Two Words"], " "), ["Zq", "Two", "Words"]);
    // A usable one splits only between names.
    assert_eq!(split(&["Zq A; Zq B"], "; "), ["Zq A", "Zq B"]);
    assert_eq!(split(&["Zq A, Zq B"], ", "), ["Zq A", "Zq B"]);
    assert_eq!(split(&["Zq Sander; Zq/Zr"], "; "), ["Zq Sander", "Zq/Zr"]);
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[derive(Clone)]
struct Fixture {
    album: &'static str,
    artists: Vec<String>,
    album_artists: Vec<String>,
    number: u32,
    compilation: bool,
}

fn track(album: &'static str, artists: &[&str], number: u32) -> Fixture {
    Fixture {
        album,
        artists: owned(artists),
        album_artists: Vec::new(),
        number,
        compilation: false,
    }
}

fn choose(fixtures: &[Fixture]) -> Vec<Option<(String, Rule)>> {
    choose_with(fixtures, &[])
}

fn choose_with(
    fixtures: &[Fixture],
    existing: &[ExistingAlbum<'_>],
) -> Vec<Option<(String, Rule)>> {
    let paths: Vec<String> = (0..fixtures.len()).map(|i| format!("{i:03}.m4a")).collect();
    let tracks: Vec<TrackNames<'_>> = fixtures
        .iter()
        .zip(&paths)
        .map(|(f, path)| TrackNames {
            placement: Placement {
                album: f.album,
                disc_number: None,
                track_number: Some(f.number),
                path,
                compilation: f.compilation,
            },
            artists: &f.artists,
            album_artists: &f.album_artists,
        })
        .collect();
    album_artists(&tracks, existing)
        .into_iter()
        .map(|c| c.map(|c| (c.name, c.rule)))
        .collect()
}

fn chosen(name: &str, rule: Rule) -> Option<(String, Rule)> {
    Some((name.to_owned(), rule))
}

#[test]
fn an_album_shares_the_artist_on_every_track() {
    let result = choose(&[
        track("Zq Album", &["Zq Main", "Zq Guest A"], 2),
        track("Zq Album", &["Zq Main"], 1),
        track("ZQ ALBUM", &["Zq Guest B", "zq main"], 3),
        track("Zq Other", &["Zq Main", "Zq Guest A"], 1),
    ]);
    assert_eq!(
        result,
        [
            chosen("Zq Main", Rule::Common),
            chosen("Zq Main", Rule::Common),
            chosen("Zq Main", Rule::Common),
            // A single-track album: its first common name.
            chosen("Zq Main", Rule::Common),
        ]
    );
}

#[test]
fn the_first_tracks_order_and_spelling_decide_between_common_artists() {
    let result = choose(&[
        track("Zq Duo", &["zq b", "Zq A"], 2),
        track("Zq Duo", &["Zq A", "Zq B"], 1),
    ]);
    assert_eq!(
        result,
        [chosen("Zq A", Rule::Common), chosen("Zq A", Rule::Common)]
    );
    // The input order does not matter.
    let result = choose(&[
        track("Zq Duo", &["Zq A", "Zq B"], 1),
        track("Zq Duo", &["zq b", "Zq A"], 2),
    ]);
    assert_eq!(
        result,
        [chosen("Zq A", Rule::Common), chosen("Zq A", Rule::Common)]
    );
}

#[test]
fn without_a_common_artist_each_track_takes_its_first() {
    // Linked through Zq Guest and Zq Two, one album, but no artist is on
    // every track.
    let result = choose(&[
        track("Zq Split", &["Zq One", "Zq Guest"], 1),
        track("Zq Split", &["Zq Guest", "Zq Two"], 2),
        track("Zq Split", &["Zq Two"], 3),
    ]);
    assert_eq!(
        result,
        [
            chosen("Zq One", Rule::FirstListed),
            chosen("Zq Guest", Rule::FirstListed),
            chosen("Zq Two", Rule::FirstListed)
        ]
    );
}

#[test]
fn same_named_albums_by_other_artists_stay_apart() {
    let tracks = || {
        [
            track("Zq Hits", &["Zq P"], 1),
            track("Zq Hits", &["Zq Guest", "Zq P"], 2),
            track("Zq Hits", &["Zq Q"], 1),
        ]
    };
    let expected = [
        chosen("Zq P", Rule::Common),
        chosen("Zq P", Rule::Common),
        chosen("Zq Q", Rule::Common),
    ];
    assert_eq!(choose(&tracks()), expected);
    // P's album already on the phone: P's tracks join it; Q's stay apart.
    let phone = [ExistingAlbum {
        album: "Zq Hits",
        album_artist: "Zq P",
    }];
    assert_eq!(
        choose_with(&tracks(), &phone),
        [
            chosen("Zq P", Rule::PhoneAlbum),
            chosen("Zq P", Rule::PhoneAlbum),
            chosen("Zq Q", Rule::Common),
        ]
    );
    // A track of that name that names neither P nor the guest is an album
    // of its own, and P's album keeps P.
    let mut more = tracks().to_vec();
    more.push(track("Zq Hits", &["Zq Other"], 3));
    assert_eq!(
        choose(&more),
        [
            chosen("Zq P", Rule::Common),
            chosen("Zq P", Rule::Common),
            chosen("Zq Q", Rule::Common),
            chosen("Zq Other", Rule::Common),
        ]
    );
}

#[test]
fn album_names_compare_as_the_collection_planner_compares_them() {
    assert_eq!(album_key("Zq Album"), album_key("ZQ ALBUM"));
    // Not all ASCII: exactly, so these are two album names.
    assert_ne!(album_key("Zq Café"), album_key("ZQ CAFé"));
    assert_eq!(
        choose(&[
            track("Zq Café", &["Zq Main", "Zq Guest"], 1),
            track("ZQ CAFé", &["Zq Guest", "Zq Main"], 2),
        ]),
        [
            chosen("Zq Main", Rule::Common),
            chosen("Zq Guest", Rule::Common)
        ]
    );
}

#[test]
fn album_artist_tags_and_compilations() {
    let mut tagged = track("Zq Tagged", &["Zq Guest", "Zq Main"], 1);
    tagged.album_artists = owned(&["Zq Label Name"]);
    let mut several = track("Zq Tagged", &["Zq Main"], 2);
    several.album_artists = owned(&["Zq Main", "Zq Guest"]);
    let plain = track("Zq Tagged", &["Zq Main", "Zq Other"], 3);
    let mut compilation = track("Zq Tagged", &["Zq Somebody"], 4);
    compilation.album_artists = owned(&["Zq Various"]);
    compilation.compilation = true;
    let result = choose(&[tagged, several, plain, compilation]);
    assert_eq!(
        result,
        [
            // One name: kept as it is. No other track names it, so it is an
            // album of its own.
            chosen("Zq Label Name", Rule::Tag),
            // Several names, and the plain track's credit: both name Zq Main.
            chosen("Zq Main", Rule::Common),
            chosen("Zq Main", Rule::Common),
            None,
        ]
    );
    // A single-name tag counts as its track's names: it links that track to
    // the one whose tag lists Zq Guest too, and no artist is on every track.
    let mut tagged = track("Zq Linked", &["Zq Main"], 1);
    tagged.album_artists = owned(&["Zq Guest"]);
    let mut several = track("Zq Linked", &["Zq Main"], 2);
    several.album_artists = owned(&["Zq Main", "Zq Guest"]);
    let plain = track("Zq Linked", &["Zq Main", "Zq Other"], 3);
    assert_eq!(
        choose(&[tagged, several, plain]),
        [
            chosen("Zq Guest", Rule::Tag),
            chosen("Zq Main", Rule::FirstListed),
            chosen("Zq Main", Rule::FirstListed),
        ]
    );
    let mut several = track("Zq Pair", &["Zq Main"], 1);
    several.album_artists = owned(&["Zq Main", "Zq Guest"]);
    let mut other = track("Zq Pair", &["Zq Guest"], 2);
    other.album_artists = owned(&["Zq Guest", "Zq Main"]);
    assert_eq!(
        choose(&[several, other]),
        [
            chosen("Zq Main", Rule::Common),
            chosen("Zq Main", Rule::Common)
        ]
    );
}

#[derive(Clone)]
struct Tags {
    album: &'static str,
    artist: Vec<String>,
    sort_artist: Vec<String>,
    album_artist: Vec<String>,
    sort_album_artist: Vec<String>,
    number: u32,
    compilation: bool,
    join_sort_artist: bool,
}

fn tags(album: &'static str, artist: &[&str], number: u32) -> Tags {
    Tags {
        album,
        artist: owned(artist),
        sort_artist: Vec::new(),
        album_artist: Vec::new(),
        sort_album_artist: Vec::new(),
        number,
        compilation: false,
        join_sort_artist: false,
    }
}

fn assigned(
    all: &[Tags],
    existing: &[ExistingAlbum<'_>],
    settings: &Settings,
) -> Vec<Option<Assigned>> {
    let paths: Vec<String> = (0..all.len()).map(|i| format!("{i:03}.flac")).collect();
    let tracks: Vec<TrackTags<'_>> = all
        .iter()
        .zip(&paths)
        .map(|(t, path)| TrackTags {
            placement: Placement {
                album: t.album,
                disc_number: None,
                track_number: Some(t.number),
                path,
                compilation: t.compilation,
            },
            artist: &t.artist,
            sort_artist: &t.sort_artist,
            album_artist: &t.album_artist,
            sort_album_artist: &t.sort_album_artist,
            join_sort_artist: t.join_sort_artist,
        })
        .collect();
    assign(&tracks, existing, settings)
}

fn credits(
    artist: &str,
    album_artist: Option<&str>,
    sort_album_artist: Option<&str>,
    rule: Option<Rule>,
) -> Option<Assigned> {
    Some(Assigned {
        credits: Credits {
            artist: artist.into(),
            sort_artist: None,
            album_artist: album_artist.map(Into::into),
            sort_album_artist: sort_album_artist.map(Into::into),
        },
        rule,
    })
}

#[test]
fn shared_credits_send_an_album_artist_only_where_it_adds_one() {
    let all = [
        tags("Zq Album", &["Zq Main & Zq Guest"], 1),
        tags("Zq Album", &["Zq Main"], 2),
        tags("Zq Album", &["Zq Main", "Zq Guest B"], 3),
        tags("Zq Single", &["Zq Solo"], 1),
    ];
    assert_eq!(
        assigned(&all, &[], &Settings::default()),
        [
            credits(
                "Zq Main; Zq Guest",
                Some("Zq Main"),
                None,
                Some(Rule::Common)
            ),
            // Filed under its own credit already: nothing is added.
            credits("Zq Main", None, None, Some(Rule::Common)),
            credits(
                "Zq Main; Zq Guest B",
                Some("Zq Main"),
                None,
                Some(Rule::Common)
            ),
            credits("Zq Solo", None, None, Some(Rule::Common)),
        ]
    );
    let joined = Settings {
        album_artist: AlbumArtistMode::Shared,
        separator: " & ".into(),
    };
    assert_eq!(
        assigned(&all, &[], &joined)[0],
        credits(
            "Zq Main & Zq Guest",
            Some("Zq Main"),
            None,
            Some(Rule::Common)
        )
    );
}

#[test]
fn tags_mode_keeps_the_files_album_artist_and_still_joins_names() {
    let mut tagged = tags("Zq Album", &["Zq Main feat. Zq Guest"], 1);
    tagged.album_artist = owned(&["Zq Main / Zq Other"]);
    tagged.sort_album_artist = owned(&["Main, Zq / Other, Zq"]);
    tagged.sort_artist = owned(&["Main, Zq", "Guest, Zq"]);
    let plain = tags("Zq Album", &["Zq Main & Zq Guest"], 2);
    let settings = Settings {
        album_artist: AlbumArtistMode::Tags,
        separator: "; ".into(),
    };
    assert_eq!(
        assigned(&[tagged, plain], &[], &settings),
        [
            Some(Assigned {
                credits: Credits {
                    artist: "Zq Main; Zq Guest".into(),
                    sort_artist: Some("Main, Zq".into()),
                    album_artist: Some("Zq Main; Zq Other".into()),
                    sort_album_artist: Some("Main, Zq / Other, Zq".into()),
                },
                rule: Some(Rule::Tag),
            }),
            credits("Zq Main; Zq Guest", None, None, None),
        ]
    );
}

#[test]
fn sort_tags_are_never_split_or_deduplicated_even_with_comma_separator() {
    let mut single_tag = tags("Zq Album", &["Zq Main", "Zq Guest"], 1);
    single_tag.album_artist = owned(&["Zq Main"]);
    single_tag.sort_artist = owned(&["Main, Zq / Guest, Zq"]);
    single_tag.sort_album_artist = owned(&["Main, Zq"]);

    let mut derived = tags("Zq Album", &["Zq Main", "Zq Guest"], 2);
    derived.album_artist = owned(&["Zq Main / Zq Guest"]);
    derived.sort_artist = owned(&["Main, Zq", "Guest, Zq"]);
    derived.sort_album_artist = owned(&["Main, Zq / Guest, Zq"]);

    let comma = Settings {
        album_artist: AlbumArtistMode::Shared,
        separator: ", ".into(),
    };
    assert_eq!(
        assigned(&[single_tag, derived], &[], &comma),
        [
            // Single-name album-artist tag keeps its sort tag untouched.
            Some(Assigned {
                credits: Credits {
                    artist: "Zq Main, Zq Guest".into(),
                    sort_artist: Some("Main, Zq / Guest, Zq".into()),
                    album_artist: Some("Zq Main".into()),
                    sort_album_artist: Some("Main, Zq".into()),
                },
                rule: Some(Rule::Tag),
            }),
            // Derived album artist clears sort_album_artist, while sort_artist
            // keeps its first tag untouched rather than splitting on ", ".
            Some(Assigned {
                credits: Credits {
                    artist: "Zq Main, Zq Guest".into(),
                    sort_artist: Some("Main, Zq".into()),
                    album_artist: Some("Zq Main".into()),
                    sort_album_artist: None,
                },
                rule: Some(Rule::Common),
            }),
        ]
    );
}

#[test]
fn a_single_name_tag_keeps_its_sort_and_a_compilation_its_tag() {
    let mut tagged = tags("Zq Album", &["Zq Guest", "The Zq Main"], 1);
    tagged.album_artist = owned(&["The Zq Main"]);
    tagged.sort_album_artist = owned(&["Zq Main, The"]);
    let mut compilation = tags("Zq Hits", &["Zq One & Zq Two"], 1);
    compilation.album_artist = owned(&["Zq Various"]);
    compilation.compilation = true;
    let mut untagged_compilation = tags("Zq Hits", &["Zq Three"], 2);
    untagged_compilation.compilation = true;
    assert_eq!(
        assigned(
            &[tagged, compilation, untagged_compilation],
            &[],
            &Settings::default()
        ),
        [
            credits(
                "Zq Guest; The Zq Main",
                Some("The Zq Main"),
                Some("Zq Main, The"),
                Some(Rule::Tag)
            ),
            credits("Zq One; Zq Two", Some("Zq Various"), None, Some(Rule::Tag)),
            // No tag to keep: nothing is derived for a compilation.
            credits("Zq Three", None, None, None),
        ]
    );
}

#[test]
fn a_pushed_track_joins_the_one_phone_album_by_an_artist_it_names() {
    let pushed = [tags("Zq Album", &["Zq Guest", "Zq Main"], 4)];
    let one = [
        ExistingAlbum {
            album: "ZQ ALBUM",
            album_artist: "Zq Main",
        },
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "Zq Stranger",
        },
        ExistingAlbum {
            album: "Zq Other",
            album_artist: "Zq Guest",
        },
    ];
    assert_eq!(
        assigned(&pushed, &one, &Settings::default()),
        [credits(
            "Zq Guest; Zq Main",
            Some("Zq Main"),
            None,
            Some(Rule::PhoneAlbum)
        )]
    );
    // Two albums of that name by artists the track names: the track's own rule.
    let two = [
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "Zq Main",
        },
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "zq guest",
        },
    ];
    assert_eq!(
        assigned(&pushed, &two, &Settings::default()),
        [credits(
            "Zq Guest; Zq Main",
            Some("Zq Guest"),
            None,
            Some(Rule::Common)
        )]
    );
    // A track with an album-artist tag naming one artist keeps it.
    let mut tagged = tags("Zq Album", &["Zq Guest", "Zq Main"], 4);
    tagged.album_artist = owned(&["Zq Guest"]);
    assert_eq!(
        assigned(&[tagged], &one, &Settings::default())[0]
            .as_ref()
            .unwrap()
            .rule,
        Some(Rule::Tag)
    );
}

#[test]
fn a_pushed_album_joins_a_phone_album_only_together() {
    let phone = [ExistingAlbum {
        album: "Zq Album",
        album_artist: "Zq Guest",
    }];
    // One track names the phone album's artist, the others don't: none joins
    // it, and the three stay in one album under the artist they share.
    let pushed = [
        tags("Zq Album", &["Zq Main", "Zq Guest"], 1),
        tags("Zq Album", &["Zq Main"], 2),
        tags("Zq Album", &["Zq Main"], 3),
    ];
    assert_eq!(
        assigned(&pushed, &phone, &Settings::default()),
        [
            credits(
                "Zq Main; Zq Guest",
                Some("Zq Main"),
                None,
                Some(Rule::Common)
            ),
            credits("Zq Main", None, None, Some(Rule::Common)),
            credits("Zq Main", None, None, Some(Rule::Common)),
        ]
    );
    // Every track names it: all join it, ahead of the artist listed first.
    let pushed = [
        tags("Zq Album", &["Zq Main", "Zq Guest"], 1),
        tags("Zq Album", &["Zq Other", "zq guest"], 2),
    ];
    assert_eq!(
        assigned(&pushed, &phone, &Settings::default()),
        [
            credits(
                "Zq Main; Zq Guest",
                Some("Zq Guest"),
                None,
                Some(Rule::PhoneAlbum)
            ),
            credits(
                "Zq Other; zq guest",
                Some("Zq Guest"),
                None,
                Some(Rule::PhoneAlbum)
            ),
        ]
    );
}

#[test]
fn flac_repeated_sort_artist_entries_join_in_order_without_duplicates() {
    let mut flac = tags("Zq Album", &["Zq Artist A", "Zq Artist B"], 1);
    flac.sort_artist = owned(&["A, Zq", "", "B, Zq", "A, Zq"]);
    flac.join_sort_artist = true;
    let mut other = flac.clone();
    other.join_sort_artist = false;
    let out = assigned(&[flac, other], &[], &Settings::default());
    assert_eq!(
        out[0].as_ref().unwrap().credits.sort_artist.as_deref(),
        Some("A, Zq, B, Zq")
    );
    assert_eq!(
        out[1].as_ref().unwrap().credits.sort_artist.as_deref(),
        Some("A, Zq")
    );
}

#[test]
fn zero_name_artist_tracks_are_excluded_from_album_grouping() {
    // An unsendable track (empty or separator-only artist) with a non-empty
    // album_artist must not bridge unrelated same-named albums, become
    // members[0], or break Rule::Common / Rule::PhoneAlbum for valid tracks.
    let mut bridge = tags("Zq Hits", &["; "], 1);
    bridge.album_artist = owned(&["Zq P; Zq Q"]);
    let p_track = tags("Zq Hits", &["Zq P", "Zq Guest"], 2);
    let q_track = tags("Zq Hits", &["Zq Q", "Zq Other"], 3);
    assert_eq!(
        assigned(&[bridge, p_track, q_track], &[], &Settings::default()),
        [
            None,
            credits("Zq P; Zq Guest", Some("Zq P"), None, Some(Rule::Common)),
            credits("Zq Q; Zq Other", Some("Zq Q"), None, Some(Rule::Common)),
        ]
    );

    // Must not block Rule::Common or Rule::PhoneAlbum on the valid tracks,
    // nor dictate spelling by taking track 1.
    let mut blank_artist = tags("Zq Album", &[""], 1);
    blank_artist.album_artist = owned(&["zq guest; Zq Stranger"]);
    let valid_a = tags("Zq Album", &["Zq Main", "Zq Guest"], 2);
    let valid_b = tags("Zq Album", &["Zq Guest", "Zq Main"], 3);
    assert_eq!(
        assigned(
            &[blank_artist.clone(), valid_a.clone(), valid_b.clone()],
            &[],
            &Settings::default(),
        ),
        [
            None,
            credits(
                "Zq Main; Zq Guest",
                Some("Zq Main"),
                None,
                Some(Rule::Common)
            ),
            credits(
                "Zq Guest; Zq Main",
                Some("Zq Main"),
                None,
                Some(Rule::Common)
            ),
        ]
    );
    let phone = [ExistingAlbum {
        album: "Zq Album",
        album_artist: "Zq Main",
    }];
    assert_eq!(
        assigned(
            &[blank_artist, valid_a, valid_b],
            &phone,
            &Settings::default(),
        ),
        [
            None,
            credits(
                "Zq Main; Zq Guest",
                Some("Zq Main"),
                None,
                Some(Rule::PhoneAlbum)
            ),
            credits(
                "Zq Guest; Zq Main",
                Some("Zq Main"),
                None,
                Some(Rule::PhoneAlbum)
            ),
        ]
    );
}

#[test]
fn phone_album_requires_a_single_matching_row_regardless_of_order() {
    let pushed = [tags("Zq Album", &["Zq Guest", "Zq Main"], 1)];
    // Two distinct phone album rows whose artists fold alike (ASCII case).
    let ascii_fwd = [
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "Zq Main",
        },
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "ZQ MAIN",
        },
    ];
    let ascii_rev = [ascii_fwd[1].clone(), ascii_fwd[0].clone()];
    let expected_ascii = [credits(
        "Zq Guest; Zq Main",
        Some("Zq Guest"),
        None,
        Some(Rule::Common),
    )];
    assert_eq!(
        assigned(&pushed, &ascii_fwd, &Settings::default()),
        expected_ascii
    );
    assert_eq!(
        assigned(&pushed, &ascii_rev, &Settings::default()),
        expected_ascii
    );

    // Non-ASCII case variants (distinct rows on the phone): must not collapse
    // into one and pick Rule::PhoneAlbum or depend on existing order.
    let pushed_non_ascii = [tags("Zq Album", &["Zq Guest", "Μάριος"], 1)];
    let non_ascii_fwd = [
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "Μάριος",
        },
        ExistingAlbum {
            album: "Zq Album",
            album_artist: "μάριος",
        },
    ];
    let non_ascii_rev = [non_ascii_fwd[1].clone(), non_ascii_fwd[0].clone()];
    let expected_non_ascii = [credits(
        "Zq Guest; Μάριος",
        Some("Zq Guest"),
        None,
        Some(Rule::Common),
    )];
    assert_eq!(
        assigned(&pushed_non_ascii, &non_ascii_fwd, &Settings::default()),
        expected_non_ascii
    );
    assert_eq!(
        assigned(&pushed_non_ascii, &non_ascii_rev, &Settings::default()),
        expected_non_ascii
    );
}
