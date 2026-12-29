use crate::entity::field::{FieldPath, FieldValue};
use std::rc::Rc;

#[derive(Clone, Debug, Default)]
pub(crate) struct FieldState {
    children: FieldChildren,
    pub(crate) value: Option<FieldValue>,
}

impl FieldState {
    #[inline]
    pub(crate) fn children(&self) -> &[FieldState] {
        self.children.as_slice()
    }

    #[inline]
    pub(crate) fn get_value(&self, fp: &FieldPath) -> Option<&FieldValue> {
        self.get_state(fp).and_then(|x| x.value.as_ref())
    }

    #[inline]
    pub(crate) fn get_state(&self, fp: &FieldPath) -> Option<&FieldState> {
        let mut current_state = self;
        for i in 0..=fp.last {
            current_state = current_state.children().get(fp.path[i] as usize)?;
        }
        Some(current_state)
    }

    #[inline]
    fn slot(&mut self, fp: &FieldPath) -> &mut Self {
        let mut current_state = self;
        for i in 0..=fp.last {
            let index = fp.path[i] as usize;
            let children = current_state.children.make_mut();
            while children.len() <= index {
                children.push(FieldState::default());
            }
            current_state = &mut children[index];
        }
        current_state
    }

    #[inline]
    pub(crate) fn set(&mut self, fp: &FieldPath, v: FieldValue) {
        self.slot(fp).value = Some(v);
    }

    #[inline]
    pub(crate) fn apply_update(&mut self, fp: &FieldPath, v: FieldValue) {
        let current_state = self.slot(fp);
        #[cfg(feature = "deadlock")]
        if let FieldValue::Unsigned32(len) = &v {
            let len = *len as usize;
            if current_state.children().len() > len {
                current_state.children.make_mut().truncate(len);
            }
        }
        current_state.value = Some(v);
    }
}

#[derive(Clone, Debug, Default)]
struct FieldChildren {
    shared: Option<Rc<Vec<FieldState>>>,
}

impl FieldChildren {
    #[inline]
    fn as_slice(&self) -> &[FieldState] {
        self.shared
            .as_deref()
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    #[inline]
    fn make_mut(&mut self) -> &mut Vec<FieldState> {
        Rc::make_mut(self.shared.get_or_insert_with(|| Rc::new(Vec::new())))
    }
}

#[cfg(all(test, feature = "deadlock"))]
mod tests {
    use super::*;
    use FieldValue::{Boolean, Unsigned32};

    fn path(numbers: &[u16]) -> FieldPath {
        let mut fp = FieldPath::default();
        fp.path[..numbers.len()].copy_from_slice(numbers);
        fp.last = numbers.len() - 1;
        fp
    }

    #[test]
    fn shorter_list_hides_entries_by_index_and_drops_the_old_tail() {
        let mut state = FieldState::default();
        let list = path(&[4]);
        let first = path(&[4, 0]);
        let last = path(&[4, 2]);
        state.apply_update(&list, Unsigned32(3));
        state.apply_update(&first, Unsigned32(17));
        state.apply_update(&last, Unsigned32(33));
        let baseline = state.clone();
        state.apply_update(&list, Unsigned32(1));
        assert_eq!(state.get_value(&first), Some(&Unsigned32(17)));
        assert!(state.get_value(&last).is_none());
        assert_eq!(state.get_state(&list).unwrap().children().len(), 1);
        state.apply_update(&list, Unsigned32(3));
        assert!(state.get_value(&last).is_none());
        state.apply_update(&last, Unsigned32(19));
        assert_eq!(state.get_value(&last), Some(&Unsigned32(19)));
        assert_eq!(baseline.get_value(&last), Some(&Unsigned32(33)));
        assert_eq!(baseline.get_value(&list), Some(&Unsigned32(3)));
    }

    #[test]
    fn empty_list_drops_entire_records_but_leaves_the_parent_and_its_siblings() {
        let mut state = FieldState::default();
        let list = path(&[2, 1, 0]);
        let item = path(&[2, 1, 0, 0, 3]);
        let sibling = path(&[2, 1, 1]);
        state.apply_update(&list, Unsigned32(1));
        state.apply_update(&item, Boolean(true));
        state.apply_update(&sibling, Unsigned32(45));
        state.apply_update(&list, Unsigned32(0));
        assert_eq!(state.get_value(&list), Some(&Unsigned32(0)));
        assert_eq!(state.get_value(&sibling), Some(&Unsigned32(45)));
        assert!(state.get_state(&item).is_none());
        assert!(state.get_state(&list).unwrap().children().is_empty());
    }

    #[test]
    fn length_growth_is_sparse_and_pointer_flags_are_not_lengths() {
        let mut state = FieldState::default();
        let object = path(&[1]);
        let list = path(&[1, 3]);
        let entry = path(&[1, 3, 0]);
        state.apply_update(&object, Boolean(true));
        state.apply_update(&list, Unsigned32(1));
        state.apply_update(&entry, Unsigned32(42));
        state.apply_update(&list, Unsigned32(1));
        state.apply_update(&list, Unsigned32(u32::MAX));
        state.apply_update(&object, Boolean(false));
        assert_eq!(state.get_value(&entry), Some(&Unsigned32(42)));
        assert_eq!(state.get_state(&list).unwrap().children().len(), 1);
    }
}
