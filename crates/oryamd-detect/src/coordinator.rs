//! Streaming coordinator of the MVP structure detectors.
//!
//! Raw paragraphs are processed iteratively through a bounded line cursor
//! ([`window::Cursor`]): every step looks at one window of at most
//! `WINDOW_MAX_LINES` / `WINDOW_MAX_BYTES` and either starts or continues a
//! table/list session, emits a heading, or emits a bounded paragraph. A small
//! carry-over ([`CARRY_LINES`]) keeps structures that straddle a window
//! boundary from being missed without enlarging the window. Only one window,
//! the current table chunk and the original paragraph block are held at a
//! time; the document is never collected.

use std::collections::VecDeque;

use oryamd_core::{
    AnnotationValue, Block, BlockKind, DecodeError, DetectCfg, DetectMode, IrEvent, IrStream,
    SourceKind, TABLE_CHUNK_MAX_BYTES, TABLE_CHUNK_MAX_ROWS,
};

use crate::cascade::{Cascade, CascadeCounters};
use crate::heading;
use crate::list;
use crate::rules::{
    with_evidence, Detection, HEADING_MIN_CONFIDENCE, WINDOW_MAX_BYTES, WINDOW_MAX_LINES,
};
use crate::table;
use crate::window;

/// Lines carried from the end of an unrecognized window into the next one.
///
/// Two lines cover the shortest structures that can straddle a window
/// boundary: a three-row table, a two-line underlined heading and a pair of
/// numbered list items. At least one line is always consumed, so long
/// paragraphs with no structure always make progress.
const CARRY_LINES: usize = 2;

/// Lazy iterator returned by [`crate::analyze`].
pub struct Analyzer {
    input: IrStream,
    cascade: Cascade,
    ready: VecDeque<IrEvent>,
    next_table_id: u64,
    cursor: Option<window::Cursor>,
    table: Option<table::Session>,
    list: Option<list::Session>,
}

impl Analyzer {
    pub(crate) fn new(
        input: IrStream,
        cfg: DetectCfg,
        counters: std::sync::Arc<CascadeCounters>,
    ) -> Self {
        Self {
            input,
            cascade: Cascade::new(cfg, counters),
            ready: VecDeque::new(),
            next_table_id: 0,
            cursor: None,
            table: None,
            list: None,
        }
    }

    fn eligible(&self, block: &Block) -> bool {
        match self.cascade.cfg().mode {
            DetectMode::Off => false,
            DetectMode::Auto => block.source == SourceKind::Raw,
            DetectMode::Force => matches!(block.source, SourceKind::Raw | SourceKind::Native),
        }
    }

    fn begin_block(&mut self, block: Block) -> Result<window::Cursor, Block> {
        if !self.eligible(&block) || !matches!(block.kind, BlockKind::Paragraph { .. }) {
            return Err(block);
        }
        let Some(text) = window::paragraph_text(&block) else {
            return Err(block);
        };
        if text.is_empty() {
            return Err(block);
        }
        Ok(window::Cursor::new(
            text,
            block.source,
            block.annotations.clone(),
        ))
    }

    /// Advances the active paragraph/session by one bounded step.
    /// Returns `false` when the analyzer needs the next input event.
    fn step(&mut self) -> bool {
        if self.table.is_some() {
            self.step_table();
            return true;
        }
        if self.list.is_some() {
            self.step_list();
            return true;
        }
        let Some(cursor) = self.cursor.as_mut() else {
            return false;
        };
        if cursor.is_empty() {
            self.cursor = None;
            return true;
        }
        let view = cursor.window(WINDOW_MAX_LINES, WINDOW_MAX_BYTES);
        if view.is_empty() {
            self.cursor = None;
            return true;
        }
        let at_start = cursor.at_start();
        let has_more = cursor.has_more_after(view.len());

        // Try every line of the bounded window as a structure start: a table
        // or list may begin anywhere after plain prose within the same
        // paragraph. At most WINDOW_MAX_LINES attempts are made.
        for start in 0..view.len() {
            let slice = &view[start..];
            if !self.cascade.tier0_line(&slice[0]) {
                continue;
            }
            if let Some((mut session, consumed)) = table::Session::start(
                slice,
                TABLE_CHUNK_MAX_ROWS,
                TABLE_CHUNK_MAX_BYTES,
                &mut self.next_table_id,
                &self.cascade,
            ) {
                self.emit_paragraph_prefix(start, true);
                self.ready.extend(session.take_ready());
                if let Some(cursor) = self.cursor.as_mut() {
                    cursor.advance_lines(consumed);
                    cursor.mark_detected();
                }
                self.table = Some(session);
                return true;
            }
            if let Some((session, consumed)) = list::Session::start(slice) {
                self.emit_paragraph_prefix(start, true);
                if let Some(cursor) = self.cursor.as_mut() {
                    cursor.advance_lines(consumed);
                    cursor.mark_detected();
                }
                self.list = Some(session);
                return true;
            }
            let candidate = if at_start && start == 0 {
                heading::detect(slice)
            } else {
                heading::detect_in_window(slice)
            };
            if let Some(Detection {
                mut events,
                consumed,
            }) = candidate
            {
                self.emit_paragraph_prefix(start, true);
                for event in &mut events {
                    if let IrEvent::Block(block) = event {
                        self.decorate_block(block, HEADING_MIN_CONFIDENCE);
                    }
                }
                self.ready.extend(events);
                if let Some(cursor) = self.cursor.as_mut() {
                    cursor.advance_lines(consumed);
                    cursor.mark_detected();
                }
                return true;
            }
        }

        // No structure in this window: emit a bounded paragraph and keep a
        // small overlap so structures crossing the boundary are still found.
        let carried = if has_more {
            CARRY_LINES.min(view.len().saturating_sub(1))
        } else {
            0
        };
        self.emit_paragraph_prefix(view.len() - carried, false);
        true
    }

    fn emit_paragraph_prefix(&mut self, count: usize, detected: bool) {
        if count == 0 {
            return;
        }
        let Some(cursor) = self.cursor.as_mut() else {
            return;
        };
        if detected {
            cursor.mark_detected();
        }
        let text = cursor.consume_lines(count);
        let block = cursor.paragraph_block(text);
        self.ready.push_back(IrEvent::Block(block));
    }

    fn step_table(&mut self) {
        let Some(view) = self
            .cursor
            .as_ref()
            .map(|cursor| cursor.window(WINDOW_MAX_LINES, WINDOW_MAX_BYTES))
        else {
            self.finish_table();
            return;
        };
        let mut consumed = 0usize;
        let mut ended = false;
        {
            let session = self.table.as_mut().expect("active table session");
            for line in &view {
                if session.push_line(line) {
                    consumed += 1;
                } else {
                    ended = true;
                    break;
                }
            }
            self.ready.extend(session.take_ready());
        }
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.advance_lines(consumed);
        }
        let exhausted = self
            .cursor
            .as_ref()
            .map_or(true, |cursor| cursor.is_empty());
        if ended || exhausted {
            self.finish_table();
        }
    }

    fn finish_table(&mut self) {
        if let Some(session) = self.table.take() {
            self.ready.extend(session.finish());
        }
    }

    fn step_list(&mut self) {
        let Some(view) = self
            .cursor
            .as_ref()
            .map(|cursor| cursor.window(WINDOW_MAX_LINES, WINDOW_MAX_BYTES))
        else {
            self.finish_list();
            return;
        };
        let mut consumed = 0usize;
        let mut ended = false;
        {
            let session = self.list.as_mut().expect("active list session");
            for line in &view {
                if session.push_line(line) {
                    consumed += 1;
                } else {
                    ended = true;
                    break;
                }
            }
        }
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.advance_lines(consumed);
        }
        let exhausted = self
            .cursor
            .as_ref()
            .map_or(true, |cursor| cursor.is_empty());
        if ended || exhausted {
            self.finish_list();
        }
    }

    fn finish_list(&mut self) {
        if let Some(session) = self.list.take() {
            let mut event = session.finish();
            if let IrEvent::Block(ref mut block) = event {
                self.decorate_block(block, 0.80);
            }
            self.ready.push_back(event);
        }
    }

    fn decorate_block(&mut self, block: &mut Block, min_confidence: f64) {
        let rule = match block.annotations.get(oryamd_core::ANNOTATION_RULE) {
            Some(AnnotationValue::Str(rule)) => rule.clone(),
            _ => crate::rules::RULE_LIST_BULLET.to_owned(),
        };
        let evidence = self.cascade.tier1_misc_evidence(&rule, min_confidence);
        if let Some(AnnotationValue::Float(confidence)) = block
            .annotations
            .get(oryamd_core::ANNOTATION_CONFIDENCE)
            .cloned()
        {
            with_evidence(&mut block.annotations, confidence, &evidence);
        }
    }
}

impl Iterator for Analyzer {
    type Item = Result<IrEvent, DecodeError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(Ok(event));
            }
            if self.step() {
                continue;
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
                Ok(IrEvent::Block(block)) => match self.begin_block(block) {
                    Ok(cursor) => self.cursor = Some(cursor),
                    Err(block) => return Some(Ok(IrEvent::Block(block))),
                },
            }
        }
    }
}
