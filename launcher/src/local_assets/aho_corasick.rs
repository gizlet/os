//! Pure-Rust Aho-Corasick multi-pattern byte matcher with BFS failure links.
//!
//! Zero external crate dependencies (Gizlet OS builds inside Bazel with locked
//! `crate_universe`). Used by [`super::rule_tree::CompiledRuleTree`] to match
//! all `contains` literals across a single pass of a file's <= 64 KiB header.

use std::collections::VecDeque;

#[derive(Default, Clone, Debug)]
struct Node {
    /// Sorted `(byte, next_state)` transitions (compact & cache-friendly).
    next: Vec<(u8, usize)>,
    fail: usize,
    /// Dictionary suffix link: next ancestor along failure chain that has outputs.
    dict: usize,
    /// Pattern IDs ending directly at this state.
    outputs: Vec<usize>,
}

impl Node {
    fn get(&self, b: u8) -> Option<usize> {
        self.next.binary_search_by_key(&b, |&(k, _)| k).ok().map(|i| self.next[i].1)
    }

    fn insert(&mut self, b: u8, state: usize) {
        match self.next.binary_search_by_key(&b, |&(k, _)| k) {
            Ok(i) => self.next[i].1 = state,
            Err(i) => self.next.insert(i, (b, state)),
        }
    }
}

/// Multi-pattern exact byte matcher compiled from a list of byte literals.
#[derive(Clone, Debug)]
pub struct AhoCorasickTrie {
    nodes: Vec<Node>,
    pattern_count: usize,
}

impl Default for AhoCorasickTrie {
    fn default() -> Self {
        Self::new()
    }
}

impl AhoCorasickTrie {
    pub fn new() -> Self {
        Self { nodes: vec![Node::default()], pattern_count: 0 }
    }

    /// Compiles `patterns` into a finite automaton with BFS failure and dictionary links.
    /// Empty patterns are ignored.
    pub fn build<P: AsRef<[u8]>>(patterns: &[P]) -> Self {
        let mut trie = Self::new();
        for (id, pat) in patterns.iter().enumerate() {
            let bytes = pat.as_ref();
            if bytes.is_empty() {
                continue;
            }
            let mut state = 0usize;
            for &b in bytes {
                if let Some(next) = trie.nodes[state].get(b) {
                    state = next;
                } else {
                    let next = trie.nodes.len();
                    trie.nodes.push(Node::default());
                    trie.nodes[state].insert(b, next);
                    state = next;
                }
            }
            trie.nodes[state].outputs.push(id);
            trie.pattern_count += 1;
        }
        trie.build_failure_links();
        trie
    }

    pub fn is_empty(&self) -> bool {
        self.pattern_count == 0
    }

    fn build_failure_links(&mut self) {
        let mut queue = VecDeque::new();
        let root_children: Vec<(u8, usize)> = self.nodes[0].next.clone();
        for (_, child) in root_children {
            self.nodes[child].fail = 0;
            self.nodes[child].dict = 0;
            queue.push_back(child);
        }
        while let Some(state) = queue.pop_front() {
            let children: Vec<(u8, usize)> = self.nodes[state].next.clone();
            for (b, child) in children {
                let mut f = self.nodes[state].fail;
                while f != 0 && self.nodes[f].get(b).is_none() {
                    f = self.nodes[f].fail;
                }
                let fail_target = self.nodes[f].get(b).unwrap_or(0);
                self.nodes[child].fail = fail_target;
                self.nodes[child].dict = if !self.nodes[fail_target].outputs.is_empty() {
                    fail_target
                } else {
                    self.nodes[fail_target].dict
                };
                queue.push_back(child);
            }
        }
    }

    /// Scans `haystack` in one linear pass and invokes `on_match(pattern_id, end_exclusive)`
    /// for every pattern occurrence (including overlapping and suffix patterns).
    pub fn find_all<F: FnMut(usize, usize)>(&self, haystack: &[u8], mut on_match: F) {
        if self.is_empty() {
            return;
        }
        let mut state = 0usize;
        for (idx, &b) in haystack.iter().enumerate() {
            while state != 0 && self.nodes[state].get(b).is_none() {
                state = self.nodes[state].fail;
            }
            state = self.nodes[state].get(b).unwrap_or(0);
            let end = idx + 1;
            let mut cur = state;
            while cur != 0 {
                for &pat_id in &self.nodes[cur].outputs {
                    on_match(pat_id, end);
                }
                cur = self.nodes[cur].dict;
            }
        }
    }

    /// Returns `true` as soon as any compiled pattern occurs in `haystack`.
    pub fn matches_any(&self, haystack: &[u8]) -> bool {
        if self.is_empty() {
            return false;
        }
        let mut state = 0usize;
        for &b in haystack {
            while state != 0 && self.nodes[state].get(b).is_none() {
                state = self.nodes[state].fail;
            }
            state = self.nodes[state].get(b).unwrap_or(0);
            if !self.nodes[state].outputs.is_empty() || self.nodes[state].dict != 0 {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_overlapping_and_suffix_patterns_in_one_pass() {
        let patterns = ["ULJM-05066", "JM-05", "05066", "NOTFOUND", "ULUS-10001"];
        let ac = AhoCorasickTrie::build(&patterns);
        let mut buf = vec![0u8; 0xd000];
        buf[0xc800..0xc800 + 10].copy_from_slice(b"ULJM-05066");
        let mut hits = Vec::new();
        ac.find_all(&buf, |id, end| hits.push((id, end)));
        assert!(hits.contains(&(0, 0xc800 + 10)));
        assert!(hits.contains(&(1, 0xc800 + 7)));
        assert!(hits.contains(&(2, 0xc800 + 10)));
        assert!(!hits.iter().any(|&(id, _)| id == 3 || id == 4));
    }

    #[test]
    fn empty_trie_produces_no_matches() {
        let ac = AhoCorasickTrie::build::<&[u8]>(&[]);
        assert!(ac.is_empty());
        let mut count = 0;
        ac.find_all(b"anything", |_, _| count += 1);
        assert_eq!(count, 0);
    }
}
