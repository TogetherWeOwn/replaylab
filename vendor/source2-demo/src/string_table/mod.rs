//! String table system for managing game data.
//!
//! String tables are a key-value storage mechanism used by Source 2 games to
//! store various game data like hero names, item names, modifiers, and more.
//!
//! # Overview
//!
//! Each string table has:
//! - A name (e.g., "ActiveModifiers", "EntityNames")
//! - Rows containing key-value pairs
//! - Optional user data associated with each entry
//!
//! # Examples
//!
//! ## Accessing string tables
//!
//! ```no_run
//! use source2_demo::prelude::*;
//!
//! #[derive(Default)]
//! struct TableReader;
//!
//! impl Observer for TableReader {
//!     fn interests(&self) -> Interests {
//!         Interests::STRING_TABLE_STATE | Interests::STRING_TABLE_ENTRIES
//!     }
//!
//!     fn on_string_table(
//!         &mut self,
//!         ctx: &Context,
//!         st: &StringTable,
//!         modified: &[i32],
//!     ) -> ObserverResult {
//!         println!(
//!             "Table '{}' updated: {} rows modified",
//!             st.name(),
//!             modified.len()
//!         );
//!
//!         // Iterate all rows
//!         for row in st.iter() {
//!             println!("Key: {}", row.key());
//!         }
//!
//!         Ok(())
//!     }
//! }
//! ```
//!
//! ## Finding specific string tables
//!
//! ```no_run
//! use source2_demo::prelude::*;
//!
//! # fn example(ctx: &Context) -> anyhow::Result<()> {
//! // Get string table by name
//! let modifiers = ctx.string_tables().get_by_name("ActiveModifiers")?;
//! println!("Active modifiers: {}", modifiers.iter().count());
//!
//! // Get by index
//! let table = ctx.string_tables().get_by_id(0)?;
//! # Ok(())
//! # }
//! ```

mod container;
mod rewrite;
mod row;

pub use container::*;
pub use rewrite::StringTableEntryUpdate;
pub use row::*;

pub(crate) use rewrite::{
    rewrite_create_string_table, rewrite_demo_string_table_items, rewrite_update_string_table,
    PackedStringTableFormat, PackedStringTableState,
};

use crate::entity::BaselineContainer;
use crate::error::StringTableError;
use crate::reader::{BitsReader, SliceReader};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) const DECAL_PRECACHE_TABLE: &str = "decalprecache";

/// A string table containing key-value pairs.
///
/// String tables store game data in a table format where each row has a key
/// (string) and optional value (binary data). They're used for various purposes
/// like tracking active modifiers, entity names, particle systems, etc.
///
/// # Usage Patterns
///
/// ## Accessing player data
///
/// ```no_run
/// use source2_demo::prelude::*;
/// use source2_demo::proto::CMsgPlayerInfo;
///
/// # fn example(ctx: &Context) -> anyhow::Result<()> {
/// let userinfo = ctx.string_tables().get_by_name("userinfo")?;
/// let row = userinfo.get_row(0)?;
///
/// if let Some(data) = row.value() {
///     let player_info = CMsgPlayerInfo::decode(data)?;
///     println!("Player: {}", player_info.name());
/// }
/// # Ok(())
/// # }
/// ```
///
/// ## Listing all entries
///
/// ```no_run
/// use source2_demo::prelude::*;
///
/// # fn example(table: &StringTable) {
/// for row in table.iter() {
///     println!("Key: {}", row.key());
///     if let Some(value) = row.value() {
///         println!("  Value size: {} bytes", value.len());
///     }
/// }
/// # }
/// ```
#[derive(Clone, Default)]
pub struct StringTable {
    pub(crate) index: i32,
    pub(crate) name: String,
    pub(crate) items: Vec<StringTableRow>,
    pub(crate) format: PackedStringTableFormat,
    pub(crate) keys: RefCell<Vec<Vec<u8>>>,
}

impl StringTable {
    pub(crate) fn from_create_message(
        index: usize,
        msg: &crate::proto::CSvcMsgCreateStringTable,
    ) -> Result<Self, crate::error::ParserError> {
        Ok(Self {
            index: index as i32,
            name: msg.name().into(),
            items: vec![],
            format: PackedStringTableFormat::from_create_message(msg)?,
            keys: RefCell::new(vec![Vec::new(); 32]),
        })
    }

    /// Returns the table's numeric index.
    pub fn index(&self) -> i32 {
        self.index
    }

    /// Returns the table's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns an iterator over all rows in the string table.
    ///
    /// This allows you to inspect all key-value pairs stored in the table.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use source2_demo::prelude::*;
    ///
    /// # fn example(ctx: &Context) -> anyhow::Result<()> {
    /// let table = ctx.string_tables().get_by_name("ActiveModifiers")?;
    ///
    /// for row in table.iter() {
    ///     println!("Key: {}", row.key());
    ///     if let Some(value) = row.value() {
    ///         println!("  Value size: {} bytes", value.len());
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn iter(&self) -> impl Iterator<Item = &StringTableRow> {
        self.items.iter()
    }

    /// See [`get_row`](StringTable::get_row) - this method is deprecated in
    /// favor of the more clearly named `get_row`.
    #[deprecated]
    pub fn get_row_by_index(&self, idx: usize) -> Result<&StringTableRow, StringTableError> {
        self.get_row(idx)
    }

    /// Gets a specific row by its index in the string table.
    ///
    /// Each string table is essentially a list of key-value pairs.
    /// This retrieves the row at the specified position.
    ///
    /// # Arguments
    ///
    /// * `idx` - The row index (0-based)
    ///
    /// # Errors
    ///
    /// Returns [`StringTableError::RowNotFoundByIndex`] if the index is out of
    /// bounds.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use source2_demo::prelude::*;
    ///
    /// # fn example(ctx: &Context) -> anyhow::Result<()> {
    /// let userinfo = ctx.string_tables().get_by_name("userinfo")?;
    ///
    /// // Get player info at slot 0
    /// let row = userinfo.get_row(0)?;
    /// println!("Slot 0 key: {}", row.key());
    /// # Ok(())
    /// # }
    /// ```
    pub fn get_row(&self, idx: usize) -> Result<&StringTableRow, StringTableError> {
        self.items
            .get(idx)
            .ok_or(StringTableError::RowNotFoundByIndex(
                idx as i32,
                self.name.clone(),
            ))
    }

    pub(crate) fn parse(
        &mut self,
        baselines: &mut BaselineContainer,
        buf: &[u8],
        num_updates: i32,
    ) -> Result<Vec<i32>, StringTableError> {
        let items = &mut self.items;
        let mut reader = SliceReader::new(buf);
        let mut index = -1;
        let mut delta_pos = 0;
        let mut keys = self.keys.borrow_mut();

        let mut modified = vec![];

        if self.name == DECAL_PRECACHE_TABLE {
            return Ok(modified);
        }

        for _ in 0..num_updates {
            reader.refill();

            index += 1;
            if !reader.read_bool() {
                index += reader.read_var_u32() as i32 + 1;
            }

            let key = reader
                .read_bool()
                .then(|| decode_table_key(&mut reader, &mut keys, &mut delta_pos));

            let value = reader.read_bool().then(|| {
                let mut is_compressed = false;
                let bit_size = if let Some(bits) = self.format.fixed_bits {
                    bits
                } else {
                    if (self.format.flags & 0x1) != 0 {
                        is_compressed = reader.read_bool();
                    }
                    if self.format.var_int_bit_counts {
                        reader.read_ubit_var() * 8
                    } else {
                        reader.read_bits(17) * 8
                    }
                };

                let value = Rc::new(if is_compressed {
                    let mut decoder = snap::raw::Decoder::new();
                    decoder
                        .decompress_vec(&reader.read_bits_as_bytes(bit_size))
                        .unwrap()
                } else {
                    reader.read_bits_as_bytes(bit_size)
                });

                if self.name == "instancebaseline" {
                    let baseline_key = key
                        .as_deref()
                        .or_else(|| items.get(index as usize).map(|item| item.key.as_str()));
                    if let Some(baseline_key) = baseline_key {
                        baselines.add_baseline(baseline_key.parse().unwrap_or(-1), value.clone());
                    }
                }

                value
            });

            if let Some(x) = items.get_mut(index as usize) {
                if let Some(k) = key {
                    x.key = k;
                }
                x.value = value;
            } else {
                items.push(StringTableRow::new(index, key.unwrap_or_default(), value));
            }

            modified.push(index);
        }

        Ok(modified)
    }
}

// Prefix lengths in Source 2 string tables are byte counts. A shared
// prefix can end inside a UTF-8 character. Decode after joining the suffix.
fn decode_table_key(
    reader: &mut SliceReader<'_>,
    keys: &mut [Vec<u8>],
    delta_pos: &mut usize,
) -> String {
    let base = if *delta_pos > 32 { *delta_pos & 31 } else { 0 };
    let mut key = if reader.read_bool() {
        let pos = (base + reader.read_bits_unchecked(5) as usize) & 31;
        let size = reader.read_bits_unchecked(5) as usize;
        if *delta_pos < pos {
            Vec::new()
        } else {
            keys[pos].get(..size).unwrap_or_default().to_vec()
        }
    } else {
        Vec::new()
    };
    key.extend_from_slice(reader.read_table_suffix());
    let result = String::from_utf8_lossy(&key).into_owned();
    keys[*delta_pos & 31] = key;
    *delta_pos += 1;
    result
}

#[cfg(test)]
mod key_bytes_tests {
    use super::*;
    #[test]
    fn delta_size_can_end_mid_codepoint() {
        // C3 is a shared first byte. The suffix A9 completes a different letter.
        let mut keys = vec![Vec::<u8>::new(); 32];
        keys[0] = b"abcd\xc3\xa0".to_vec();
        let mut position = 1;
        let bits = (1_u64 | (5 << 6) | (0xa9 << 11) | (0x21 << 19)).to_le_bytes();
        let mut reader = SliceReader::new(&bits);
        reader.refill();
        let text = decode_table_key(&mut reader, &mut keys, &mut position);
        assert_eq!(text, "abcd\u{e9}!");
        assert_eq!(keys[1], b"abcd\xc3\xa9!");
        assert_eq!(position, 2);
    }
}

#[cfg(test)]
mod fixed_width_tests {
    use super::*;
    use crate::proto::CSvcMsgCreateStringTable;

    fn fixed(bytes: i32, bits: i32) -> CSvcMsgCreateStringTable {
        CSvcMsgCreateStringTable {
            user_data_fixed_size: Some(true),
            user_data_size: Some(bytes),
            user_data_size_bits: Some(bits),
            ..Default::default()
        }
    }

    #[test]
    fn changing_one_two_bit_value_preserves_the_next_entry() {
        let format = PackedStringTableFormat::from_create_message(&fixed(1, 2)).unwrap();
        let mut state = PackedStringTableState::new(format);
        let mut seen = Vec::new();
        let data = state
            .rewrite(&[0xb5, 0x03], 2, |entry| {
                seen.push((entry.index(), entry.value().unwrap().to_vec()));
                if entry.index() == 0 {
                    entry.set_value([1]);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, [(0, vec![2]), (1, vec![3])]);
        assert_eq!(data, Some(vec![0xad, 0x03]));
        let mut table = StringTable::from_create_message(0, &fixed(1, 2)).unwrap();
        table
            .parse(&mut BaselineContainer::default(), &data.unwrap(), 2)
            .unwrap();
        assert_eq!(table.items[0].value(), Some([1].as_slice()));
        assert_eq!(table.items[1].value(), Some([3].as_slice()));
    }

    #[test]
    fn both_readers_preserve_two_unaligned_eight_byte_values() {
        let packet = [
            0x7d, 0x6f, 0x5e, 0x4d, 0x3c, 0x2b, 0x1a, 0x09, 0x28, 0x84, 0x0c, 0x95, 0x1d, 0xa6,
            0x2e, 0xb7, 0x3f,
        ];
        let mut table = StringTable::from_create_message(0, &fixed(8, 64)).unwrap();
        let changed = table
            .parse(&mut BaselineContainer::default(), &packet, 2)
            .unwrap();
        assert_eq!(changed, [0, 1]);
        let values = [0x0123456789abcdef_u64, 0xfedcba9876543210_u64];
        for (row, value) in table.iter().zip(values) {
            assert_eq!(row.value().unwrap(), value.to_le_bytes());
        }
        let mut state = PackedStringTableState::from_table(&table);
        let encoded = state
            .rewrite(&packet, 2, |entry| {
                let bytes = values[entry.index() as usize].to_le_bytes();
                assert_eq!(entry.value().unwrap(), bytes);
                entry.set_value(bytes);
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!(encoded, packet);
    }

    #[test]
    fn an_absent_bit_count_keeps_the_legacy_width() {
        let mut msg = fixed(2, 0);
        msg.user_data_size_bits = None;
        let mut table = StringTable::from_create_message(0, &msg).unwrap();
        table
            .parse(&mut BaselineContainer::default(), &[0xb5, 0x03], 2)
            .unwrap();
        assert_eq!(table.items[1].value().unwrap(), [3]);
    }

    #[test]
    fn impossible_fixed_widths_fail_before_parsing() {
        for msg in [fixed(1, -1), fixed(-1, 2), fixed(1, 9)] {
            assert!(StringTable::from_create_message(0, &msg).is_err());
        }
    }
}
