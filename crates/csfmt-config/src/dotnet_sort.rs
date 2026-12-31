//! The sort behind .NET's `OrderBy`, for comparisons that are not a total order.
//!
//! With a consistent comparison every stable sort gives the same result. Roslyn orders naming
//! rules with a comparison that can be cyclic, and then the result depends on the algorithm:
//! LINQ sorts the indices with `Span<int>.Sort` (an introspective sort) and breaks ties by
//! index.

use std::cmp::Ordering;

/// Sorts `items` like `items.OrderBy(...)` with `compare` as the whole chain of keys.
pub(crate) fn sort_by<T>(items: &mut Vec<T>, compare: impl Fn(&T, &T) -> Ordering) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    let depth_limit = 2 * (order.len().max(1).ilog2() + 1);
    let less = |&x: &usize, &y: &usize| compare(&items[x], &items[y]).then(x.cmp(&y)).is_lt();
    intro_sort(&mut order, depth_limit, &less);
    let mut slots: Vec<Option<T>> = items.drain(..).map(Some).collect();
    items.extend(order.into_iter().filter_map(|i| slots[i].take()));
}

fn intro_sort(mut keys: &mut [usize], mut depth_limit: u32, less: &impl Fn(&usize, &usize) -> bool) {
    while keys.len() > 1 {
        if keys.len() <= 16 {
            match keys.len() {
                2 => swap_if_greater(keys, 0, 1, less),
                3 => {
                    swap_if_greater(keys, 0, 1, less);
                    swap_if_greater(keys, 0, 2, less);
                    swap_if_greater(keys, 1, 2, less);
                }
                _ => insertion_sort(keys, less),
            }
            return;
        }
        if depth_limit == 0 {
            heap_sort(keys, less);
            return;
        }
        depth_limit -= 1;
        let pivot = partition(keys, less);
        let (low, high) = keys.split_at_mut(pivot);
        intro_sort(&mut high[1..], depth_limit, less);
        keys = low;
    }
}

fn swap_if_greater(keys: &mut [usize], i: usize, j: usize, less: &impl Fn(&usize, &usize) -> bool) {
    if less(&keys[j], &keys[i]) {
        keys.swap(i, j);
    }
}

fn insertion_sort(keys: &mut [usize], less: &impl Fn(&usize, &usize) -> bool) {
    for i in 1..keys.len() {
        let mut j = i;
        while j > 0 && less(&keys[j], &keys[j - 1]) {
            keys.swap(j, j - 1);
            j -= 1;
        }
    }
}

/// Median of three. Returns the final position of the pivot.
fn partition(keys: &mut [usize], less: &impl Fn(&usize, &usize) -> bool) -> usize {
    let hi = keys.len() - 1;
    let middle = hi / 2;
    swap_if_greater(keys, 0, middle, less);
    swap_if_greater(keys, 0, hi, less);
    swap_if_greater(keys, middle, hi, less);
    let pivot = keys[middle];
    keys.swap(middle, hi - 1);
    let (mut left, mut right) = (0, hi - 1);
    while left < right {
        left += 1;
        while less(&keys[left], &pivot) {
            left += 1;
        }
        right -= 1;
        // .NET throws when a cyclic comparison runs off the start; stopping there is safe.
        while right > 0 && less(&pivot, &keys[right]) {
            right -= 1;
        }
        if left >= right {
            break;
        }
        keys.swap(left, right);
    }
    if left != hi - 1 {
        keys.swap(left, hi - 1);
    }
    left
}

fn heap_sort(keys: &mut [usize], less: &impl Fn(&usize, &usize) -> bool) {
    let n = keys.len();
    for i in (1..=n / 2).rev() {
        down_heap(keys, i, n, less);
    }
    for i in (2..=n).rev() {
        keys.swap(0, i - 1);
        down_heap(keys, 1, i - 1, less);
    }
}

fn down_heap(keys: &mut [usize], mut i: usize, n: usize, less: &impl Fn(&usize, &usize) -> bool) {
    let moved = keys[i - 1];
    while i <= n / 2 {
        let mut child = 2 * i;
        if child < n && less(&keys[child - 1], &keys[child]) {
            child += 1;
        }
        if !less(&moved, &keys[child - 1]) {
            break;
        }
        keys[i - 1] = keys[child - 1];
        i = child;
    }
    keys[i - 1] = moved;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_total_order_sorts_stably_at_every_size() {
        for n in [0, 1, 2, 3, 4, 16, 17, 40, 200, 1000] {
            let mut items: Vec<(usize, usize)> = (0..n).map(|i| (i * 7919 % 13, i)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|&(key, _)| key);
            sort_by(&mut items, |a, b| a.0.cmp(&b.0));
            assert_eq!(items, expected);
        }
    }
}
