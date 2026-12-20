//! Streaming coordinator of the MVP structure detectors.

use std::collections::VecDeque;

use oryamd_core::{
    Block, BlockKind, DecodeError, DetectCfg, DetectMode, IrEvent, IrStream, SourceKind,
    TABLE_CHUNK_MAX_BYTES, TABLE_CHUNK_MAX_ROWS,
};

use crate::heading;
use crate::list;
use crate::rules::Detection;
use crate::table;
use crate::window;

/// Lazy iterator returned by [`crate::analyze`].
pub struct Analyzer {
    input: IrStream,
    cfg: DetectCfg,
    ready: VecDeque<IrEvent>,
    next_table_id: u64,
}

impl Analyzer {
    pub(crate) fn new(input: IrStream, cfg: DetectCfg) -> Self {
        Self {
            input,
            cfg,
            ready: VecDeque::new(),
            next_table_id: 0,
        }
    }

    fn eligible(&self, block: &Block) -> bool {
        match self.cfg.mode {
            DetectMode::Off => false,
            DetectMode::Auto => block.source == SourceKind::Raw,
            DetectMode::Force => matches!(block.source, SourceKind::Raw | SourceKind::Native),
        }
    }

    fn process_block(&mut self, block: Block) -> Vec<IrEvent> {
        if !self.eligible(&block) || !matches!(block.kind, BlockKind::Paragraph { .. }) {
            return vec![IrEvent::Block(block)];
        }
        let Some(text) = window::paragraph_text(&block) else {
            return vec![IrEvent::Block(block)];
        };
        let lines = window::split_lines(&text);
        let (view, rest) = window::take_window(
            &lines,
            crate::rules::WINDOW_MAX_LINES,
            crate::rules::WINDOW_MAX_BYTES,
        );
        if view.is_empty() {
            return vec![IrEvent::Block(block)];
        }

        let detection = table::detect(
            &view,
            TABLE_CHUNK_MAX_ROWS,
            TABLE_CHUNK_MAX_BYTES,
            &mut self.next_table_id,
        )
        .or_else(|| list::detect(&view))
        .or_else(|| heading::detect(&view));
        let Some(Detection { events, consumed }) = detection else {
            return vec![IrEvent::Block(block)];
        };

        let mut tail = view[consumed.min(view.len())..].to_vec();
        tail.extend(rest);
        let mut output = events;
        if !tail.is_empty() {
            output.push(IrEvent::Block(window::remainder_block(&tail)));
        }
        output
    }
}

impl Iterator for Analyzer {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(Ok(event));
            }
            let event = self.input.next()?;
            match event {
                Err(error) => return Some(Err(error)),
                Ok(IrEvent::TableChunk(chunk)) => {
                    if chunk.is_last {
                        self.next_table_id = self.next_table_id.saturating_add(1);
                    }
                    return Some(Ok(IrEvent::TableChunk(chunk)));
                }
                Ok(IrEvent::Block(block)) => {
                    let events = self.process_block(block);
                    self.ready.extend(events);
                }
            }
        }
    }
}
