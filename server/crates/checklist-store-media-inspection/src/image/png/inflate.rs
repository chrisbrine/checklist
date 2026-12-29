use miniz_oxide::inflate::{
    TINFLStatus,
    core::{
        DecompressorOxide, decompress,
        inflate_flags::{TINFL_FLAG_HAS_MORE_INPUT, TINFL_FLAG_PARSE_ZLIB_HEADER},
    },
};

const INFLATE_WINDOW: usize = 32 * 1024;

pub(super) struct PngScanlines {
    passes: [(usize, usize); 7],
    pass_count: usize,
    pass_idx: usize,
    rows_left: usize,
    offset: usize,
}

impl PngScanlines {
    pub(super) fn new(
        width: usize,
        height: usize,
        bits_per_pixel: usize,
        interlaced: bool,
    ) -> Self {
        const ADAM7: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let spec: &[_] = if interlaced { &ADAM7 } else { &[(0, 0, 1, 1)] };
        let mut passes = [(0, 0); 7];
        let mut pass_count = 0;
        for &(x, y, dx, dy) in spec {
            let columns = width.saturating_sub(x).div_ceil(dx);
            let rows = height.saturating_sub(y).div_ceil(dy);
            let active = columns != 0 && rows != 0;
            passes[pass_count] = ((columns * bits_per_pixel).div_ceil(8) + 1, rows);
            pass_count += usize::from(active);
        }
        let rows_left = if pass_count > 0 { passes[0].1 } else { 0 };
        Self {
            passes,
            pass_count,
            pass_idx: 0,
            rows_left,
            offset: 0,
        }
    }

    fn consume(&mut self, mut bytes: &[u8]) -> Option<()> {
        while !bytes.is_empty() {
            bytes = self.consume_step(bytes)?;
        }
        Some(())
    }

    fn consume_step<'a>(&mut self, mut bytes: &'a [u8]) -> Option<&'a [u8]> {
        let stride = self.passes.get(self.pass_idx)?.0;
        if self.pass_idx >= self.pass_count {
            return None;
        }
        if self.offset == 0 {
            bytes = Self::consume_filter(bytes)?;
            self.offset = 1;
        }
        let skip = (stride - self.offset).min(bytes.len());
        self.offset += skip;
        if self.offset == stride {
            self.advance_row();
        }
        Some(&bytes[skip..])
    }

    fn consume_filter(bytes: &[u8]) -> Option<&[u8]> {
        (bytes[0] <= 4).then_some(&bytes[1..])
    }

    fn advance_row(&mut self) {
        self.offset = 0;
        self.rows_left -= 1;
        if self.rows_left > 0 {
            return;
        }
        self.pass_idx += 1;
        if self.pass_idx < self.pass_count {
            self.rows_left = self.passes[self.pass_idx].1;
        }
    }

    fn is_complete(&self) -> bool {
        self.pass_idx == self.pass_count
    }
}

pub(super) struct PngInflater {
    decomp: Box<DecompressorOxide>,
    ring: Vec<u8>,
    out_pos: usize,
    scanlines: PngScanlines,
    done: bool,
}

impl PngInflater {
    pub(super) fn new(scanlines: PngScanlines) -> Self {
        Self {
            decomp: Box::new(DecompressorOxide::new()),
            ring: vec![0u8; INFLATE_WINDOW],
            out_pos: 0,
            scanlines,
            done: false,
        }
    }

    pub(super) fn feed(&mut self, mut input: &[u8], has_more: bool) -> Option<()> {
        if self.done {
            return input.is_empty().then_some(());
        }
        if input.is_empty() && has_more {
            return Some(());
        }
        let flags = TINFL_FLAG_PARSE_ZLIB_HEADER
            | if has_more {
                TINFL_FLAG_HAS_MORE_INPUT
            } else {
                0
            };
        loop {
            let (status, consumed, written) =
                decompress(&mut self.decomp, input, &mut self.ring, self.out_pos, flags);
            input = &input[consumed..];
            self.flush_output(written)?;
            match self.step_status(status, input, has_more)? {
                true => return Some(()),
                false => continue,
            }
        }
    }

    fn flush_output(&mut self, written: usize) -> Option<()> {
        if written == 0 {
            return Some(());
        }
        let slice = &self.ring[self.out_pos..self.out_pos + written];
        self.scanlines.consume(slice)?;
        self.out_pos = (self.out_pos + written) & (INFLATE_WINDOW - 1);
        Some(())
    }

    fn step_status(&mut self, status: TINFLStatus, input: &[u8], has_more: bool) -> Option<bool> {
        match status {
            TINFLStatus::Done => {
                self.done = true;
                input.is_empty().then_some(true)
            }
            TINFLStatus::HasMoreOutput => Some(false),
            TINFLStatus::NeedsMoreInput if has_more && input.is_empty() => Some(true),
            _ => None,
        }
    }

    pub(super) fn finish(mut self) -> Option<()> {
        if !self.done {
            self.feed(&[], false)?;
        }
        (self.done && self.scanlines.is_complete()).then_some(())
    }
}
