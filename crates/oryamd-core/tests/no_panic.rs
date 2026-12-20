//! No-panic coverage for the core byte source and renderer.

use std::io::Read;

use oryamd_core::{render, Block, BlockKind, ByteSource, DecodeError, IrEvent, SourceKind};
use proptest::prelude::*;

proptest! {
    #[test]
    fn read_head_never_loses_bytes(
        bytes in prop::collection::vec(any::<u8>(), 0..2048),
        limit in 0usize..1024
    ) {
        let mut source = ByteSource::from_cursor(bytes.clone());
        let head = source.read_head(limit).expect("cursor read");
        prop_assert!(head.len() <= limit);
        prop_assert_eq!(head.as_slice(), &bytes[..head.len()]);
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).expect("cursor read");
        prop_assert_eq!(rest, bytes);
    }

    #[test]
    fn rendering_recovered_fragments_never_panics(
        fragments in prop::collection::vec(
            prop::collection::vec(any::<u8>(), 0..64),
            0..32
        )
    ) {
        let events = fragments
            .into_iter()
            .map(|bytes| {
                let raw = String::from_utf8_lossy(&bytes).into_owned();
                Ok::<_, DecodeError>(IrEvent::Block(Block::new(
                    BlockKind::Unknown { raw, hint: None },
                    SourceKind::Raw,
                )))
            })
            .collect::<Vec<_>>();
        let mut output = Vec::new();
        let _ = render(Box::new(events.into_iter()), &mut output);
    }
}
