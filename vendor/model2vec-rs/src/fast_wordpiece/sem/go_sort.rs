// Copyright 2022 The Go Authors. All rights reserved.
// Adapted from Go 1.27 sort/zsortinterface.go under GO-LICENSE.
//
// sugarme sorts literal occurrences by byte position, then by vocabulary ID
// using sort.Sort. Equal IDs can move, which changes the accepted byte spans.
// Input here is already in byte order. Later re-sorts of sorted tails are no-ops.
use super::Hit;

pub(super) fn by_id(hits: &mut [Hit]) {
    if !hits.is_sorted_by_key(|h| h.id) {
        let n = hits.len();
        sort(hits, 0, n, n.ilog2() + 1);
    }
}

fn sort(h: &mut [Hit], mut lo: usize, mut hi: usize, mut budget: u32) {
    let (mut balanced, mut partitioned) = (true, true);
    loop {
        let n = hi - lo;
        if n <= 12 {
            for i in lo + 1..hi {
                let mut j = i;
                while j > lo && h[j].id < h[j - 1].id {
                    h.swap(j, j - 1);
                    j -= 1;
                }
            }
            return;
        }
        if budget == 0 {
            heap_sort(&mut h[lo..hi]);
            return;
        }
        if !balanced {
            let mut random = n as u64;
            let mask = 2 * (1usize << n.ilog2()) - 1;
            let middle = (n / 4) * 2;
            for i in middle - 1..=middle + 1 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let other = (random as usize & mask) % n;
                h.swap(lo + i, lo + other);
            }
            budget -= 1;
        }

        let quarter = n / 4;
        let mut pivots = [lo + quarter, lo + 2 * quarter, lo + 3 * quarter];
        let mut swaps = 0;
        if n >= 50 {
            for p in &mut pivots {
                *p = median(h, [*p - 1, *p, *p + 1], &mut swaps);
            }
        }
        let mut pivot = median(h, pivots, &mut swaps);
        if swaps == 12 {
            h[lo..hi].reverse();
            pivot = hi - 1 - (pivot - lo);
            swaps = 0;
        }
        if balanced && partitioned && swaps == 0 && partial_insertion(h, lo, hi) {
            return;
        }

        let equal = lo > 0 && h[lo - 1].id >= h[pivot].id;
        h.swap(lo, pivot);
        let key = h[lo].id;
        let (mut i, mut j) = (lo + 1, hi - 1);
        let mut already = true;
        loop {
            while i <= j && if equal { h[i].id <= key } else { h[i].id < key } {
                i += 1;
            }
            while i <= j && if equal { h[j].id > key } else { h[j].id >= key } {
                j -= 1;
            }
            if i > j {
                break;
            }
            h.swap(i, j);
            i += 1;
            j -= 1;
            already = false;
        }
        if equal {
            lo = i;
            continue;
        }
        h.swap(j, lo);
        partitioned = already;
        if j - lo < hi - j {
            balanced = j - lo >= n / 8;
            sort(h, lo, j, budget);
            lo = j + 1;
        } else {
            balanced = hi - j >= n / 8;
            sort(h, j + 1, hi, budget);
            hi = j;
        }
    }
}

fn median(h: &[Hit], mut p: [usize; 3], swaps: &mut usize) -> usize {
    for (a, b) in [(0, 1), (1, 2), (0, 1)] {
        if h[p[b]].id < h[p[a]].id {
            p.swap(a, b);
            *swaps += 1;
        }
    }
    p[1]
}

fn partial_insertion(h: &mut [Hit], lo: usize, hi: usize) -> bool {
    let mut i = lo + 1;
    for _ in 0..5 {
        while i < hi && h[i].id >= h[i - 1].id {
            i += 1;
        }
        if i == hi {
            return true;
        }
        if hi - lo < 50 {
            return false;
        }
        h.swap(i, i - 1);
        if i - lo >= 2 {
            for j in (1..i).rev() {
                if h[j].id >= h[j - 1].id {
                    break;
                }
                h.swap(j, j - 1);
            }
        }
        for j in i + 1..hi {
            if h[j].id >= h[j - 1].id {
                break;
            }
            h.swap(j, j - 1);
        }
    }
    false
}

fn heap_sort(h: &mut [Hit]) {
    fn sift(h: &mut [Hit], mut root: usize) {
        while 2 * root + 1 < h.len() {
            let mut child = 2 * root + 1;
            if child + 1 < h.len() && h[child].id < h[child + 1].id {
                child += 1;
            }
            if h[root].id >= h[child].id {
                break;
            }
            h.swap(root, child);
            root = child;
        }
    }
    for i in (0..h.len() / 2).rev() {
        sift(h, i);
    }
    for end in (1..h.len()).rev() {
        h.swap(0, end);
        sift(&mut h[..end], 0);
    }
}
