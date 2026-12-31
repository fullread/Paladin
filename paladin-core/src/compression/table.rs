//! The dictionary shared by TempleOS's compressor and expander.

const MAX_BITS: u8 = 12;
const CAPACITY: usize = 1 << MAX_BITS;
const UNUSED: u16 = u16::MAX;

#[derive(Clone, Copy)]
struct Entry {
    parent: u16,
    suffix: u8,
    sibling: u16,
}

const EMPTY: Entry = Entry {
    parent: UNUSED,
    suffix: 0,
    sibling: UNUSED,
};

pub(super) struct Table {
    entries: Vec<Entry>,
    first_child: Vec<u16>,
    first_phrase: u16,
    cursor: u16,
    current: u16,
    next: u16,
    width: u8,
    next_width: u8,
}

impl Table {
    /// The native controller reserves one slot ahead. On entry, the first
    /// pair can be installed at `current`, and `next` is already reserved.
    pub(super) fn new(literal_bits: u8) -> Self {
        let first_phrase = 1 << literal_bits;
        Self {
            entries: vec![EMPTY; CAPACITY],
            first_child: vec![UNUSED; CAPACITY],
            first_phrase,
            current: first_phrase,
            next: first_phrase + 1,
            cursor: first_phrase + 2,
            width: literal_bits + 1,
            next_width: literal_bits + 1,
        }
    }

    pub(super) fn current(&self) -> u16 {
        self.current
    }

    pub(super) fn width(&self) -> u8 {
        self.width
    }

    pub(super) fn next_width(&self) -> u8 {
        self.next_width
    }

    pub(super) fn entry(&self, code: u16) -> Option<(u16, u8)> {
        let entry = self.entries[usize::from(code)];
        (entry.parent != UNUSED).then_some((entry.parent, entry.suffix))
    }

    pub(super) fn lookup(&self, parent: u16, suffix: u8) -> Option<u16> {
        let mut code = self.first_child[usize::from(parent)];
        while code != UNUSED {
            let entry = self.entries[usize::from(code)];
            if entry.suffix == suffix {
                return Some(code);
            }
            code = entry.sibling;
        }
        None
    }

    pub(super) fn insert(&mut self, parent: u16, suffix: u8) {
        let head = &mut self.first_child[usize::from(parent)];
        self.entries[usize::from(self.current)] = Entry {
            parent,
            suffix,
            sibling: *head,
        };
        *head = self.current;
    }

    /// Mirrors ArcEntryGet. At maximum width the cursor advances *before*
    /// testing each candidate, including on the first transition to 12 bits.
    pub(super) fn advance(&mut self) {
        self.current = self.next;
        self.width = self.next_width;
        if self.width < MAX_BITS {
            self.next = self.cursor;
            self.cursor += 1;
            if self.cursor == 1 << self.width {
                self.next_width += 1;
            }
        } else {
            loop {
                self.cursor += 1;
                if self.cursor == 1 << MAX_BITS {
                    self.cursor = self.first_phrase;
                }
                if self.first_child[usize::from(self.cursor)] == UNUSED {
                    break;
                }
            }
            self.next = self.cursor;
            self.retire_leaf(self.next);
        }
    }

    fn retire_leaf(&mut self, code: u16) {
        let entry = self.entries[usize::from(code)];
        if entry.parent == UNUSED {
            return;
        }
        let head = self.first_child[usize::from(entry.parent)];
        if head == code {
            self.first_child[usize::from(entry.parent)] = entry.sibling;
        } else {
            let mut previous = usize::from(head);
            while self.entries[previous].sibling != code {
                previous = usize::from(self.entries[previous].sibling);
            }
            self.entries[previous].sibling = entry.sibling;
        }
        self.entries[usize::from(code)] = EMPTY;
    }
}
