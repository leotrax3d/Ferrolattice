//! Applies core `ListDiff`s incrementally to a Slint `VecModel`, next to a
//! plain Rust mirror (`meta`) with the per-item data the UI logic needs
//! (sender for message grouping, avatar URL, ...). Nothing is rebuilt except on
//! `Reset`, so scrolling and selection survive updates.

use std::rc::Rc;

use ferrolattice_core::ListDiff;
use slint::{Model as _, VecModel};

/// Which items next to a change need their derived data recomputed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touched {
    /// Everything was replaced; derived data is already complete.
    Nothing,
    /// Items `from..=to` (clamped to the list).
    Range(usize, usize),
}

pub struct ListState<R: Clone + 'static, M> {
    pub model: Rc<VecModel<R>>,
    pub meta: Vec<M>,
}

impl<R: Clone + 'static, M> ListState<R, M> {
    pub fn new() -> Self {
        Self {
            model: Rc::new(VecModel::default()),
            meta: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.model.clear();
        self.meta.clear();
    }

    /// Applies one diff, converting items with `convert`.
    pub fn apply<T>(&mut self, diff: ListDiff<T>, mut convert: impl FnMut(T) -> (R, M)) -> Touched {
        let len = self.meta.len();
        match diff {
            ListDiff::Append(items) => {
                for item in items {
                    let (row, meta) = convert(item);
                    self.model.push(row);
                    self.meta.push(meta);
                }
                Touched::Range(len.saturating_sub(1), self.meta.len())
            }
            ListDiff::PushBack(item) => {
                let (row, meta) = convert(item);
                self.model.push(row);
                self.meta.push(meta);
                Touched::Range(len.saturating_sub(1), len)
            }
            ListDiff::PushFront(item) => {
                let (row, meta) = convert(item);
                self.model.insert(0, row);
                self.meta.insert(0, meta);
                Touched::Range(0, 1)
            }
            ListDiff::Insert { index, value } if index <= len => {
                let (row, meta) = convert(value);
                self.model.insert(index, row);
                self.meta.insert(index, meta);
                Touched::Range(index.saturating_sub(1), index + 1)
            }
            ListDiff::Set { index, value } if index < len => {
                let (row, meta) = convert(value);
                self.model.set_row_data(index, row);
                self.meta[index] = meta;
                Touched::Range(index.saturating_sub(1), index + 1)
            }
            ListDiff::Remove { index } if index < len => {
                self.model.remove(index);
                self.meta.remove(index);
                Touched::Range(index.saturating_sub(1), index)
            }
            ListDiff::PopFront if len > 0 => {
                self.model.remove(0);
                self.meta.remove(0);
                Touched::Range(0, 0)
            }
            ListDiff::PopBack if len > 0 => {
                self.model.remove(len - 1);
                self.meta.pop();
                Touched::Range(len.saturating_sub(2), len.saturating_sub(2))
            }
            ListDiff::Truncate { length } if length < len => {
                for i in (length..len).rev() {
                    self.model.remove(i);
                }
                self.meta.truncate(length);
                Touched::Range(length.saturating_sub(1), length)
            }
            ListDiff::Clear => {
                self.clear();
                Touched::Nothing
            }
            ListDiff::Reset(items) => {
                let (rows, metas): (Vec<R>, Vec<M>) = items.into_iter().map(convert).unzip();
                self.model.set_vec(rows);
                self.meta = metas;
                Touched::Nothing
            }
            // Out-of-range indices and unknown future operations are ignored.
            _ => Touched::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(list: &ListState<i32, ()>) -> Vec<i32> {
        list.model.iter().collect()
    }

    #[test]
    fn diffs_match_the_reference_implementation() {
        let diffs = vec![
            ListDiff::Reset(vec![1, 2, 3]),
            ListDiff::PushFront(0),
            ListDiff::PushBack(4),
            ListDiff::Insert { index: 2, value: 9 },
            ListDiff::Set { index: 0, value: 7 },
            ListDiff::Remove { index: 1 },
            ListDiff::PopBack,
            ListDiff::Append(vec![5, 6]),
            ListDiff::Truncate { length: 5 },
            ListDiff::Remove { index: 99 },
        ];
        let mut list = ListState::<i32, ()>::new();
        let mut reference = Vec::new();
        for diff in diffs {
            diff.clone().apply(&mut reference);
            list.apply(diff, |v| (v, ()));
        }
        assert_eq!(rows(&list), reference);
        assert_eq!(list.meta.len(), reference.len());
    }
}
