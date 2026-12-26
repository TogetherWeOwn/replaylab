use serde::Serialize;

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct Task {
    pub kind: u8,
    pub inputs: Vec<u8>,
}

pub(crate) struct Bits<'a> {
    pub bytes: &'a [u8],
    pub offset: usize,
}

impl Bits<'_> {
    pub fn skip(&mut self, width: usize) -> Option<()> {
        let next = self.offset.checked_add(width)?;
        if next > self.bytes.len().checked_mul(8)? {
            return None;
        }
        self.offset = next;
        Some(())
    }

    pub fn word(&mut self, width: u8) -> Option<u16> {
        if width > 16 {
            return None;
        }
        let mut value = 0;
        for i in 0..width {
            let b = self.bytes.get(self.offset / 8)?;
            value |= u16::from((b >> (self.offset % 8)) & 1) << i;
            self.offset += 1;
        }
        Some(value)
    }
    pub fn take(&mut self, width: u8) -> Option<u8> {
        if width > 8 {
            return None;
        }
        self.word(width).map(|v| v as u8)
    }
}

// AG2 v3 in build 6938. Input counts are inferred from replay structure.
// A new task type or width invalidates the interpretation, never the source bytes.
pub(crate) fn topology(packet: &[u8]) -> Option<Vec<Task>> {
    let mut bits = Bits {
        bytes: packet,
        offset: 0,
    };
    let width = bits.take(4)?;
    if !(1..=8).contains(&width) {
        return None;
    }
    let count = bits.take(width)?;
    if count < (1 << (width - 1)) {
        return None;
    }
    let mut used = vec![false; usize::from(count)];
    let mut tasks = Vec::with_capacity(used.len());
    for i in 0..count {
        let kind = bits.take(4)?;
        let n = match kind {
            1 | 3 | 5 | 12 => 0,
            0 | 4 | 10 | 11 => 1,
            6..=9 => 2,
            _ => return None,
        };
        let mut inputs = Vec::with_capacity(n);
        for _ in 0..n {
            let source = bits.take(width)?;
            if source >= i {
                return None;
            }
            used[usize::from(source)] = true;
            inputs.push(source);
        }
        tasks.push(Task { kind, inputs });
    }
    let padding = packet.len().checked_mul(8)?.checked_sub(bits.offset)?;
    if padding >= 8 || bits.take(padding as u8)? != 0 || !used[..used.len() - 1].iter().all(|x| *x)
    {
        return None;
    }
    Some(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_back_references_across_byte_boundaries() {
        let describe = |bytes| {
            topology(bytes)
                .unwrap()
                .into_iter()
                .map(|task| (task.kind, task.inputs))
                .collect::<Vec<_>>()
        };
        assert_eq!(describe(&[0x31, 0]), [(1, vec![])]);
        assert_eq!(
            describe(&[0xc3, 0x08, 0x8d, 0x41]),
            [(1, vec![]), (1, vec![]), (10, vec![1]), (6, vec![0, 2])]
        );
        assert_eq!(
            describe(&[0xc3, 0x50, 0x84, 0x45]),
            [(1, vec![]), (10, vec![0]), (1, vec![]), (6, vec![1, 2])]
        );
    }
    #[test]
    fn rejects_unknown_tasks_and_incomplete_or_disconnected_layouts() {
        for packet in [
            &[][..],
            &[0x31],
            &[0x31, 0, 0],
            &[0x31, 2],
            &[0x51, 0],
            &[0x21, 0],
            &[9],
            &[0x62, 4],
            &[0x62, 0x68],
            &[0x72, 0x84, 1],
        ] {
            assert_eq!(topology(packet), None, "{packet:x?}");
        }
    }
}
