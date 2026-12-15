//! Property tests: generated documents survive the roundtrip, arbitrary and mutated inputs
//! never panic and never produce an unstable AST.

use nifelheim_onml::*;
use proptest::prelude::*;

fn roundtrip_is_stable(d1: &Document) {
    let w1 = write(d1);
    let d2 = parse(&w1).unwrap_or_else(|e| panic!("written document must be valid: {e:?}\n{w1}"));
    assert_eq!(*d1, d2);
    assert_eq!(w1, write(&d2));
}

// --- generated documents -------------------------------------------------------------------

fn text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9äöü.,!?&<>\"' \t\n\r]{0,24}"
}

fn word() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9äöü.,!?&<>\"']{1,10}"
}

fn pause() -> impl Strategy<Value = Pause> {
    (0i64..=30_000).prop_map(|ms| Pause {
        ms,
        pos: Pos::default(),
    })
}

fn leaf_inline() -> impl Strategy<Value = Inline> {
    prop_oneof![
        text().prop_map(Inline::Text),
        pause().prop_map(Inline::Pause),
        (word(), word()).prop_map(|(alias, text)| Inline::Pronounce(Pronounce {
            alias,
            text,
            pos: Pos::default()
        })),
    ]
}

fn inline_item() -> impl Strategy<Value = Inline> {
    leaf_inline().prop_recursive(2, 8, 3, |inner| {
        (0usize..4, prop::collection::vec(inner, 0..3)).prop_map(|(l, content)| {
            Inline::Em(Em {
                level: EmLevel::ALL[l],
                content,
                pos: Pos::default(),
            })
        })
    })
}

fn content() -> impl Strategy<Value = Vec<Inline>> {
    (
        word(),
        prop::collection::vec(inline_item(), 0..5),
        prop::option::of(prop::collection::vec(leaf_inline(), 0..4)),
    )
        .prop_map(|(first, rest, verse)| {
            let mut c = vec![Inline::Text(first)];
            c.extend(rest);
            if let Some(v) = verse {
                let mut v = v;
                v.insert(0, Inline::Text("zeile eins\n zeile zwei".to_owned()));
                c.push(Inline::Verse(Verse {
                    content: v,
                    pos: Pos::default(),
                }));
            }
            c
        })
}

fn params() -> impl Strategy<Value = Params> {
    (
        prop::option::of(prop::sample::select(
            standard_styles()
                .iter()
                .map(|s| s.id.to_owned())
                .collect::<Vec<_>>(),
        )),
        prop::option::of(0.0f64..=1.0),
        prop::option::of(0.5f64..=2.0),
        prop::option::of(-6.0f64..=6.0),
        prop::option::of(-12.0f64..=6.0),
    )
        .prop_map(|(style, intensity, rate, pitch, gain)| Params {
            style,
            intensity,
            rate,
            pitch,
            gain,
        })
}

fn block() -> impl Strategy<Value = Block> {
    let p = Pos::default();
    prop_oneof![
        (content(), params(), any::<bool>()).prop_map(move |(content, params, speak)| {
            Block::Heading(Heading {
                id: String::new(),
                speak,
                role: None,
                src: None,
                params,
                content,
                pos: p,
            })
        }),
        (content(), params()).prop_map(move |(content, params)| Block::Say(Say {
            id: String::new(),
            role: "narrator".to_owned(),
            src: Some("b0001".to_owned()),
            params,
            content,
            pos: p,
        })),
        (word(), word(), word()).prop_map(move |(kind, reason, text)| Block::Skip(Skip {
            id: String::new(),
            kind: format!("k{}", kind.len()),
            reason,
            src: None,
            text,
            pos: p,
        })),
        word().prop_map(move |text| Block::Direction(Direction {
            id: String::new(),
            src: None,
            text,
            pos: p,
        })),
        pause().prop_map(Block::Pause),
    ]
}

fn chapter() -> impl Strategy<Value = Chapter> {
    (
        "[a-zA-Z0-9äöü <>&\"']{0,12}",
        prop::collection::vec(
            prop_oneof![
                block(),
                prop::collection::vec(block(), 0..4).prop_map(|blocks| Block::Scene(Scene {
                    id: String::new(),
                    title: Some("Szene & <1>".to_owned()),
                    style: Some("ironic".to_owned()),
                    blocks,
                    pos: Pos::default(),
                })),
            ],
            0..6,
        ),
    )
        .prop_map(|(title, blocks)| Chapter {
            id: String::new(),
            title,
            style: None,
            blocks,
            pos: Pos::default(),
        })
}

fn assign_ids(blocks: &mut [Block], n: &mut usize) {
    fn next(n: &mut usize, prefix: &str) -> String {
        *n += 1;
        format!("{prefix}{n}")
    }
    for b in blocks {
        match b {
            Block::Heading(h) => h.id = next(n, "h"),
            Block::Say(s) => s.id = next(n, "s"),
            Block::Skip(s) => s.id = next(n, "t"),
            Block::Direction(d) => d.id = next(n, "d"),
            Block::Scene(s) => {
                s.id = next(n, "sc");
                assign_ids(&mut s.blocks, n);
            }
            Block::Pause(_) => {}
        }
    }
}

fn document() -> impl Strategy<Value = Document> {
    (
        prop::collection::vec(chapter(), 0..4),
        prop::collection::vec(word(), 0..3),
    )
        .prop_map(|(mut chapters, extra_roles)| {
            let mut n = 0;
            for (i, c) in chapters.iter_mut().enumerate() {
                c.id = format!("c{i}");
                assign_ids(&mut c.blocks, &mut n);
            }
            let mut roles = vec![Role {
                id: "narrator".to_owned(),
                name: "Erzähler & Co".to_owned(),
                description: Some("a \"quoted\" <description>\nsecond line".to_owned()),
                default_style: Some("calm".to_owned()),
                pos: Pos::default(),
            }];
            for (i, name) in extra_roles.into_iter().enumerate() {
                roles.push(Role {
                    id: format!("r{i}"),
                    name,
                    description: None,
                    default_style: None,
                    pos: Pos::default(),
                });
            }
            Document {
                legacy: LegacySource::default(),
                lang: "de-DE".to_owned(),
                meta: Meta {
                    title: "Titel & <Test>".to_owned(),
                    author: Some("Autor".to_owned()),
                    source: None,
                    pos: Pos::default(),
                },
                roles,
                styles: vec![StyleDef {
                    id: "calm".to_owned(),
                    description: Some("ruhig".to_owned()),
                    extends: Some("narrative".to_owned()),
                    pos: Pos::default(),
                }],
                chapters,
                pos: Pos::default(),
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn generated_documents_roundtrip(doc in document()) {
        // Texts are arbitrary, so the first parse normalizes; from there it must be stable.
        let written = write(&doc);
        let d1 = parse(&written).unwrap_or_else(|e| panic!("generator produced invalid doc: {e:?}\n{written}"));
        roundtrip_is_stable(&d1);
        // The SSML export of a valid document is always well-formed and never panics.
        let ssml = to_ssml(&d1).ssml;
        prop_assert!(ssml.starts_with("<?xml"));
    }

    #[test]
    fn arbitrary_text_never_panics(s in "\\PC{0,300}") {
        let _ = analyze(&s);
    }

    #[test]
    fn xml_like_noise_never_panics(s in "[<>/a-z=\"' &;!?\\[\\]#0-9-]{0,300}") {
        if let Ok(d) = parse(&s) {
            roundtrip_is_stable(&d);
        }
    }

    #[test]
    fn mutated_fixtures_never_panic_and_stay_stable(
        which in 0usize..3,
        cuts in prop::collection::vec((0usize..4000, 0usize..40), 1..4),
        inserts in prop::collection::vec((0usize..4000, prop::sample::select(vec![
            "<", ">", "&", "&x;", "\"", "<!DOCTYPE a>", "<?x?>", "]]>", "<!--", "-->", "\u{1}", " ", "ä",
        ])), 0..4),
    ) {
        let names = ["beispiel.onml", "styles_extends.onml", "inline_markup.onml"];
        let path = format!("{}/tests/fixtures/valid/{}", env!("CARGO_MANIFEST_DIR"), names[which]);
        let mut text = std::fs::read_to_string(path).unwrap();
        for (at, len) in cuts {
            let at = floor_boundary(&text, at % (text.len() + 1));
            let end = floor_boundary(&text, (at + len).min(text.len()));
            text.replace_range(at..end, "");
        }
        for (at, s) in inserts {
            let at = floor_boundary(&text, at % (text.len() + 1));
            text.insert_str(at, s);
        }
        let (doc, diags) = analyze(&text);
        if let (Some(d), true) = (doc, diags.is_empty()) {
            roundtrip_is_stable(&d);
        }
    }
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}
