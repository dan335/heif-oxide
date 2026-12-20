//! Container-parser unit tests over in-memory files from `test_builder`.

use super::*;
use crate::test_builder as tb;

/// A minimal one-item file parses: pitm, iinf, iloc payload, properties.
#[test]
fn parses_minimal_single_item_file() {
    let items = [tb::TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0xAA; 10],
        props: vec![
            (true, tb::hvcc(&[(33, &[0x42, 0x01])], 4)),
            (false, tb::ispe(640, 480)),
        ],
    }];
    let file = tb::make_heic(&items, 1, &[]);
    let container = parse(&file).expect("parse");
    assert_eq!(container.primary_item, 1);
    assert_eq!(container.items[&1].item_type, *b"hvc1");
    assert_eq!(container.item_payload(1).unwrap(), vec![0xAA; 10]);

    let props: Vec<_> = container.item_properties(1).collect();
    assert_eq!(props.len(), 2);
    // hvcC marked essential, ispe not.
    assert!(props[0].0);
    assert!(matches!(props[0].1, Property::HvcC(_)));
    assert!(!props[1].0);
    assert!(matches!(
        props[1].1,
        Property::Ispe {
            width: 640,
            height: 480
        }
    ));
}

/// Multiple items get distinct payload ranges, and iref entries round-trip.
#[test]
fn parses_multiple_items_and_references() {
    let items = [
        tb::TestItem {
            id: 1,
            item_type: *b"grid",
            payload: tb::grid_payload(1, 2, 100, 50),
            props: vec![(false, tb::ispe(100, 50))],
        },
        tb::TestItem {
            id: 2,
            item_type: *b"hvc1",
            payload: vec![0x11; 5],
            props: vec![],
        },
        tb::TestItem {
            id: 3,
            item_type: *b"hvc1",
            payload: vec![0x22; 7],
            props: vec![],
        },
    ];
    let refs = [(*b"dimg", 1u32, vec![2u32, 3])];
    let file = tb::make_heic(&items, 1, &refs);
    let container = parse(&file).expect("parse");
    assert_eq!(container.item_payload(2).unwrap(), vec![0x11; 5]);
    assert_eq!(container.item_payload(3).unwrap(), vec![0x22; 7]);
    assert_eq!(container.referenced_items(1, b"dimg"), vec![2, 3]);
    assert!(container.referenced_items(1, b"auxl").is_empty());
    // Grid payload itself comes back verbatim.
    assert_eq!(container.item_payload(1).unwrap()[2], 0); // rows - 1
    assert_eq!(container.item_payload(1).unwrap()[3], 1); // cols - 1
}

/// The colr/irot/imir/clap property parsers extract the right fields.
#[test]
fn parses_transform_and_color_properties() {
    let items = [tb::TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0],
        props: vec![
            (false, tb::colr_nclx(12, 13, 6, true)),
            (true, tb::irot(3)),
            (true, tb::imir(1)),
        ],
    }];
    let file = tb::make_heic(&items, 1, &[]);
    let container = parse(&file).expect("parse");
    let props: Vec<_> = container
        .item_properties(1)
        .map(|(_, p)| p.clone())
        .collect();
    assert!(matches!(
        props[0],
        Property::Colr(ColorProperty::Nclx {
            primaries: 12,
            transfer: 13,
            matrix: 6,
            full_range: true
        })
    ));
    assert!(matches!(props[1], Property::Irot { angle: 3 }));
    assert!(matches!(props[2], Property::Imir { axis: 1 }));
}

/// A file with no accepted brand is rejected up front. (Real AVIF files
/// usually also list `mif1`, which we accept structurally — those instead
/// fail at decode time with `UnsupportedCodec("av01")`, a better error.)
#[test]
fn rejects_avif_brand() {
    let items = [tb::TestItem {
        id: 1,
        item_type: *b"av01",
        payload: vec![0],
        props: vec![],
    }];
    let file = tb::make_heic_with_brand(&items, 1, &[], b"avif");
    match parse(&file) {
        Err(HeifError::NotHeif(msg)) => assert!(msg.contains("avif"), "{msg}"),
        other => panic!("expected NotHeif, got {other:?}", other = other.err()),
    }
}

/// Arbitrary bytes are rejected, never panicked on.
#[test]
fn rejects_garbage_input() {
    assert!(parse(b"this is not a heif file at all").is_err());
    assert!(parse(&[]).is_err());
    // A valid-looking box header whose size overruns the buffer.
    let mut file = Vec::new();
    file.extend_from_slice(&1000u32.to_be_bytes());
    file.extend_from_slice(b"ftyp");
    assert!(matches!(parse(&file), Err(HeifError::Truncated(_))));
}

/// Truncating a valid file mid-meta errors instead of panicking, wherever
/// the cut lands.
#[test]
fn truncation_never_panics() {
    let items = [tb::TestItem {
        id: 1,
        item_type: *b"hvc1",
        payload: vec![0xAB; 32],
        props: vec![
            (true, tb::hvcc(&[(33, &[0x42])], 4)),
            (false, tb::ispe(8, 8)),
        ],
    }];
    let file = tb::make_heic(&items, 1, &[]);
    for len in 0..file.len() {
        // Either an error or (once meta is complete) a successful parse —
        // the point is no slice panics on any prefix.
        let _ = parse(&file[..len]);
    }
}

#[test]
fn rejects_amplified_iloc_payload() {
    let data = vec![0u8; 4097];
    let mut items = HashMap::new();
    items.insert(
        1,
        ItemInfo {
            item_type: *b"hvc1",
            protection_index: 0,
        },
    );
    let mut locations = HashMap::new();
    locations.insert(
        1,
        ItemLocation {
            construction_method: 0,
            data_reference_index: 0,
            base_offset: 0,
            extents: vec![(0, 0); u16::MAX as usize],
        },
    );
    let container = Container {
        data: &data,
        max_item_payload_bytes: crate::Limits::default().max_item_payload_bytes,
        primary_item: 1,
        items,
        locations,
        idat: None,
        properties: Vec::new(),
        associations: HashMap::new(),
        references: Vec::new(),
    };
    assert!(matches!(
        container.item_payload(1),
        Err(HeifError::Invalid(message)) if message.contains("payload exceeds")
    ));
}

#[test]
fn rejects_unaddressable_large_box_size() {
    let mut data = Vec::new();
    data.extend_from_slice(&1u32.to_be_bytes());
    data.extend_from_slice(b"free");
    data.extend_from_slice(&u64::MAX.to_be_bytes());
    let error = each_box(&data, "test", &mut |_, _| Ok(())).unwrap_err();
    assert!(matches!(
        error,
        HeifError::Invalid(_) | HeifError::Truncated(_)
    ));
}

/// iloc construction_method 1 reads payload bytes out of `idat`.
#[test]
fn reads_idat_payloads() {
    // Hand-build: meta { pitm, iinf(1 item), iloc(v1, method 1), idat }.
    let pitm = tb::full_box(b"pitm", 0, 0, &1u16.to_be_bytes());
    let mut infe_body = Vec::new();
    infe_body.extend_from_slice(&1u16.to_be_bytes());
    infe_body.extend_from_slice(&0u16.to_be_bytes());
    infe_body.extend_from_slice(b"hvc1");
    infe_body.push(0);
    let mut iinf_body = 1u16.to_be_bytes().to_vec();
    iinf_body.extend_from_slice(&tb::full_box(b"infe", 2, 0, &infe_body));
    let iinf = tb::full_box(b"iinf", 0, 0, &iinf_body);
    // iloc v1: offset_size 4 | length_size 4, base_offset_size 0 | index_size 0
    let mut iloc_body = vec![0x44, 0x00];
    iloc_body.extend_from_slice(&1u16.to_be_bytes()); // item_count
    iloc_body.extend_from_slice(&1u16.to_be_bytes()); // item_id
    iloc_body.extend_from_slice(&1u16.to_be_bytes()); // construction_method 1
    iloc_body.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
    iloc_body.extend_from_slice(&1u16.to_be_bytes()); // extent_count
    iloc_body.extend_from_slice(&2u32.to_be_bytes()); // extent_offset (into idat)
    iloc_body.extend_from_slice(&3u32.to_be_bytes()); // extent_length
    let iloc = tb::full_box(b"iloc", 1, 0, &iloc_body);
    let idat = tb::plain_box(b"idat", &[9, 9, 7, 7, 7, 9]);

    let mut meta_body = pitm;
    meta_body.extend_from_slice(&iinf);
    meta_body.extend_from_slice(&iloc);
    meta_body.extend_from_slice(&idat);
    let meta = tb::full_box(b"meta", 0, 0, &meta_body);

    let mut ftyp_body = b"heic".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    let ftyp = tb::plain_box(b"ftyp", &ftyp_body);

    let mut file = ftyp;
    file.extend_from_slice(&meta);
    let container = parse(&file).expect("parse");
    assert_eq!(container.item_payload(1).unwrap(), vec![7, 7, 7]);
}

/// `ftyp` + `meta` holding `meta_children`, with `before_meta` placed
/// between them (somewhere for absolute-offset payloads to live).
fn heif_file(before_meta: &[u8], meta_children: &[Vec<u8>]) -> Vec<u8> {
    let mut ftyp_body = b"heic".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    let mut file = tb::plain_box(b"ftyp", &ftyp_body);
    file.extend_from_slice(before_meta);
    let meta_body: Vec<u8> = meta_children.concat();
    file.extend_from_slice(&tb::full_box(b"meta", 0, 0, &meta_body));
    file
}

fn pitm16(id: u16) -> Vec<u8> {
    tb::full_box(b"pitm", 0, 0, &id.to_be_bytes())
}

/// iinf with one version-2 infe per `(id, type, protection_index)`.
fn iinf(items: &[(u16, &[u8; 4], u16)]) -> Vec<u8> {
    let mut body = (items.len() as u16).to_be_bytes().to_vec();
    for (id, item_type, protection) in items {
        let mut infe = id.to_be_bytes().to_vec();
        infe.extend_from_slice(&protection.to_be_bytes());
        infe.extend_from_slice(*item_type);
        infe.push(0);
        body.extend_from_slice(&tb::full_box(b"infe", 2, 0, &infe));
    }
    tb::full_box(b"iinf", 0, 0, &body)
}

/// iloc version 1 with 8-byte offsets and lengths, a 4-byte base offset and
/// a 4-byte extent index: the widest field layout, and several extents.
#[test]
fn reads_multi_extent_iloc_v1_with_wide_fields() {
    let free = tb::plain_box(b"free", b"..ABCDEFGH..");
    let free_payload_start = 8 + 4 + 4 + 8; // ftyp (8 + brand + minor) + free header
    let mut iloc = vec![0x88, 0x44]; // offset 8, length 8 | base 4, index 4
    iloc.extend_from_slice(&1u16.to_be_bytes()); // item_count
    iloc.extend_from_slice(&1u16.to_be_bytes()); // item_id
    iloc.extend_from_slice(&0u16.to_be_bytes()); // construction_method 0
    iloc.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
    iloc.extend_from_slice(&(free_payload_start as u32).to_be_bytes()); // base_offset
    iloc.extend_from_slice(&2u16.to_be_bytes()); // extent_count
    for (offset, length) in [(6u64, 4u64), (2, 3)] {
        iloc.extend_from_slice(&0u32.to_be_bytes()); // extent_index
        iloc.extend_from_slice(&offset.to_be_bytes());
        iloc.extend_from_slice(&length.to_be_bytes());
    }
    let file = heif_file(
        &free,
        &[
            pitm16(1),
            iinf(&[(1, b"hvc1", 0)]),
            tb::full_box(b"iloc", 1, 0, &iloc),
        ],
    );
    let container = parse(&file).expect("parse");
    assert_eq!(container.item_payload(1).unwrap(), b"EFGHABC");
}

/// The 32-bit-id versions: pitm v1, infe v3, iloc v2, ipma v1 with 15-bit
/// property indices, iref v1.
#[test]
fn reads_32_bit_item_ids_and_wide_property_indices() {
    const ID: u32 = 70_000;
    const OTHER: u32 = 70_001;
    let pitm = tb::full_box(b"pitm", 1, 0, &ID.to_be_bytes());
    let mut iinf_body = 2u32.to_be_bytes().to_vec();
    for id in [ID, OTHER] {
        let mut infe = id.to_be_bytes().to_vec();
        infe.extend_from_slice(&0u16.to_be_bytes());
        infe.extend_from_slice(b"hvc1");
        infe.push(0);
        iinf_body.extend_from_slice(&tb::full_box(b"infe", 3, 0, &infe));
    }
    let iinf = tb::full_box(b"iinf", 1, 0, &iinf_body);
    let mut iloc = vec![0x44, 0x00];
    iloc.extend_from_slice(&1u32.to_be_bytes()); // item_count
    iloc.extend_from_slice(&ID.to_be_bytes());
    iloc.extend_from_slice(&1u16.to_be_bytes()); // construction_method 1 (idat)
    iloc.extend_from_slice(&0u16.to_be_bytes());
    iloc.extend_from_slice(&1u16.to_be_bytes());
    iloc.extend_from_slice(&1u32.to_be_bytes());
    iloc.extend_from_slice(&2u32.to_be_bytes());
    let iloc = tb::full_box(b"iloc", 2, 0, &iloc);
    let idat = tb::plain_box(b"idat", &[0, 0xAB, 0xCD, 0]);
    // 200 filler properties, so the ispe sits past the 7-bit index range.
    let mut ipco = Vec::new();
    for _ in 0..200 {
        ipco.extend_from_slice(&tb::plain_box(b"fill", &[]));
    }
    ipco.extend_from_slice(&tb::ispe(320, 240));
    let mut ipma = 1u32.to_be_bytes().to_vec();
    ipma.extend_from_slice(&ID.to_be_bytes());
    ipma.push(1);
    ipma.extend_from_slice(&(0x8000u16 | 201).to_be_bytes()); // essential, index 201
    let iprp = [
        tb::plain_box(b"ipco", &ipco),
        tb::full_box(b"ipma", 1, 1, &ipma),
    ]
    .concat();
    let mut iref_entry = OTHER.to_be_bytes().to_vec();
    iref_entry.extend_from_slice(&1u16.to_be_bytes());
    iref_entry.extend_from_slice(&ID.to_be_bytes());
    let iref = tb::full_box(b"iref", 1, 0, &tb::plain_box(b"thmb", &iref_entry));
    let file = heif_file(
        &[],
        &[pitm, iinf, iloc, idat, tb::plain_box(b"iprp", &iprp), iref],
    );

    let container = parse(&file).expect("parse");
    assert_eq!(container.primary_item, ID);
    assert_eq!(container.item(OTHER).unwrap().item_type, *b"hvc1");
    assert_eq!(container.item_payload(ID).unwrap(), vec![0xAB, 0xCD]);
    let props: Vec<_> = container.item_properties(ID).collect();
    assert_eq!(props.len(), 1);
    assert!(props[0].0, "essential bit");
    assert_eq!(container.ispe(ID), Some((320, 240)));
    assert_eq!(container.referenced_items(OTHER, b"thmb"), vec![ID]);
}

/// A 64-bit `largesize` box and a final size-0 box ("to the end of the
/// file") are walked like any other.
#[test]
fn walks_largesize_and_to_end_boxes() {
    let mut large = 1u32.to_be_bytes().to_vec();
    large.extend_from_slice(b"free");
    large.extend_from_slice(&(16u64 + 3).to_be_bytes());
    large.extend_from_slice(b"xyz");
    let mut file = heif_file(&large, &[pitm16(1), iinf(&[(1, b"hvc1", 0)])]);
    file.extend_from_slice(&0u32.to_be_bytes());
    file.extend_from_slice(b"mdat");
    file.extend_from_slice(&[1, 2, 3, 4, 5]);
    let container = parse(&file).expect("parse");
    assert_eq!(container.primary_item, 1);
}

/// Structural errors name what is missing or unsupported.
#[test]
fn reports_missing_and_unsupported_structure() {
    // No pitm.
    let file = heif_file(&[], &[iinf(&[(1, b"hvc1", 0)])]);
    assert!(matches!(parse(&file), Err(HeifError::MissingBox("pitm"))));

    // No meta at all; with a moov it is an image sequence.
    let mut ftyp_body = b"heic".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    let ftyp = tb::plain_box(b"ftyp", &ftyp_body);
    assert!(matches!(parse(&ftyp), Err(HeifError::MissingBox("meta"))));
    let mut sequence = ftyp.clone();
    sequence.extend_from_slice(&tb::plain_box(b"moov", &[]));
    match parse(&sequence) {
        Err(HeifError::Unsupported(message)) => assert!(message.contains("sequences"), "{message}"),
        other => panic!("expected Unsupported, got {:?}", other.err()),
    }
}

/// Payloads that are protected, stored in another file, or built from other
/// items are refused when read.
#[test]
fn refuses_unsupported_payload_storage() {
    // (item id, protection index, construction method, data reference)
    let cases: [(u16, u16, u16, u16, &str); 3] = [
        (1, 1, 0, 0, "protected"),
        (2, 0, 0, 1, "external file"),
        (3, 0, 2, 0, "construction_method 2"),
    ];
    let mut iloc = vec![0x44, 0x00];
    iloc.extend_from_slice(&(cases.len() as u16).to_be_bytes());
    for (id, _, method, dref, _) in cases {
        iloc.extend_from_slice(&id.to_be_bytes());
        iloc.extend_from_slice(&method.to_be_bytes());
        iloc.extend_from_slice(&dref.to_be_bytes());
        iloc.extend_from_slice(&1u16.to_be_bytes());
        iloc.extend_from_slice(&0u32.to_be_bytes());
        iloc.extend_from_slice(&1u32.to_be_bytes());
    }
    let items: Vec<(u16, &[u8; 4], u16)> = cases
        .iter()
        .map(|&(id, protection, ..)| (id, b"hvc1", protection))
        .collect();
    let file = heif_file(
        &[],
        &[pitm16(1), iinf(&items), tb::full_box(b"iloc", 1, 0, &iloc)],
    );
    let container = parse(&file).expect("parse");
    for (id, _, _, _, expected) in cases {
        match container.item_payload(u32::from(id)) {
            Err(HeifError::Unsupported(message)) => {
                assert!(message.contains(expected), "item {id}: {message}")
            }
            other => panic!("item {id}: expected Unsupported, got {other:?}"),
        }
    }
}
