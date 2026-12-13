//! A list with a fixed capacity: what the market uses where the host has
//! many of a thing (trades, levels, statuses), so the market stays a plain
//! value with no heap, and a proof can range over every one.

/// Up to `N` values, in order. What doesn't fit is dropped from the end,
/// and [`Window::dropped`] counts it, so a strategy can tell a quiet step
/// from a full window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window<T: Copy, const N: usize> {
    items: [Option<T>; N],
    len: usize,
    dropped: u32,
}

impl<T: Copy, const N: usize> Default for Window<T, N> {
    fn default() -> Self {
        Window {
            items: [None; N],
            len: 0,
            dropped: 0,
        }
    }
}

impl<T: Copy, const N: usize> Window<T, N> {
    /// An empty window.
    pub fn new() -> Self {
        Self::default()
    }

    /// The first `N` of `values`, counting the rest as dropped.
    pub fn of(values: impl IntoIterator<Item = T>) -> Self {
        let mut window = Self::new();
        for value in values {
            window.push(value);
        }
        window
    }

    /// Add `value` at the end, or count it dropped if the window is full.
    pub fn push(&mut self, value: T) {
        if self.len == N {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.items[self.len] = Some(value);
        self.len += 1;
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> + '_ {
        self.items[..self.len]
            .iter()
            .map(|item| item.as_ref().expect("items below len are set"))
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.items.get(index)?.as_ref().filter(|_| index < self.len)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// How many values didn't fit.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }
}

#[cfg(kani)]
impl<T: Copy + kani::Arbitrary, const N: usize> kani::Arbitrary for Window<T, N> {
    fn any() -> Self {
        let len: usize = kani::any();
        kani::assume(len <= N);
        let mut items = [None; N];
        for (index, item) in items.iter_mut().enumerate() {
            if index < len {
                *item = Some(kani::any());
            }
        }
        Window {
            items,
            len,
            dropped: kani::any(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_keeps_the_first_and_counts_the_rest() {
        let window: Window<u8, 3> = Window::of([1, 2, 3, 4, 5]);
        assert_eq!(window.iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(window.dropped(), 2);
        assert_eq!(window.get(2), Some(&3));
        assert_eq!(window.get(3), None);
        assert!(Window::<u8, 0>::of([1]).is_empty());
    }
}
