use super::{Language, block_end, leading, scan};

#[derive(Clone, Copy)]
struct Delimiter {
    marker: &'static [u8],
    hashes: usize,
}

impl Delimiter {
    fn read(tail: &[u8]) -> Option<Self> {
        let hashes = leading(tail, b'#');
        let suffix = &tail[hashes..];
        let marker: &[u8] = if suffix.starts_with(b"\"\"\"") {
            b"\"\"\""
        } else if suffix.starts_with(b"\"") {
            b"\""
        } else if hashes > 0 && suffix.starts_with(b"/") {
            b"/"
        } else {
            return None;
        };
        Some(Self { marker, hashes })
    }

    fn starts_escape(self, tail: &[u8]) -> bool {
        tail.first() == Some(&b'\\') && leading(&tail[1..], b'#') >= self.hashes
    }

    fn end(self, tail: &[u8], mut interpolation: impl FnMut(usize, usize)) -> usize {
        let mut index = self.hashes + self.marker.len();
        while index < tail.len() {
            let rest = &tail[index..];
            if rest.starts_with(self.marker)
                && leading(&rest[self.marker.len()..], b'#') >= self.hashes
            {
                return index + self.marker.len() + self.hashes;
            }
            if self.starts_escape(rest) {
                let segment = index + self.hashes + 1;
                index = skip_escape(tail, segment, &mut interpolation);
            } else {
                index += 1;
            }
        }
        tail.len()
    }
}

fn skip_escape(tail: &[u8], segment: usize, interpolation: &mut impl FnMut(usize, usize)) -> usize {
    let token = tail.get(segment);
    if token == Some(&b'(') {
        let end = expression_end(&tail[segment + 1..]);
        let absolute_end = segment + 1 + end;
        if tail.get(absolute_end) == Some(&b')') {
            interpolation(segment, absolute_end);
            return absolute_end + 1;
        }
    }
    (segment + 1).min(tail.len())
}

fn expression_end(input: &[u8]) -> usize {
    let mut depth = 1;
    let mut index = 0;
    while index < input.len() {
        let rest = &input[index..];
        if let Some(skip) = expression_skip(rest) {
            index += skip;
            continue;
        }
        match input[index] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => (),
        }
        if depth == 0 {
            break;
        }
        index += 1;
    }
    index
}

fn expression_skip(rest: &[u8]) -> Option<usize> {
    if rest.starts_with(b"//") {
        return Some(
            rest.iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(rest.len()),
        );
    }
    if rest.starts_with(b"/*") {
        return Some(block_end(rest));
    }
    end(rest)
}

pub(super) fn end(tail: &[u8]) -> Option<usize> {
    Delimiter::read(tail).map(|delimiter| delimiter.end(tail, |_, _| {}))
}

pub(super) fn preserve(output: &mut [u8], source: &[u8]) {
    let Some(delimiter) = Delimiter::read(source) else {
        return;
    };
    preserve_lines(output, source);
    delimiter.end(source, |open, close| {
        let interior = std::str::from_utf8(&source[open + 1..close])
            .expect("Swift string expression uses UTF-8");
        let expression = scan(interior, Language::Swift);
        output[open] = b'(';
        output[open + 1..close].copy_from_slice(expression.code.as_bytes());
        output[close] = b')';
    });
}

fn preserve_lines(output: &mut [u8], source: &[u8]) {
    for (line, original) in output
        .split_mut(|&byte| byte == b'\n')
        .zip(source.split(|&byte| byte == b'\n'))
    {
        if let Some(index) = original.iter().position(|byte| !byte.is_ascii_whitespace()) {
            line[index] = b'0';
        }
    }
}
