use super::csr::Graph;
use super::labels::LabelSet;
pub trait Succ {
    fn nodes(&self) -> usize;
    fn slots(&self, v: usize) -> usize;
    fn nth(&self, v: usize, slot: usize) -> Option<usize>;
}
#[derive(Debug, Clone, Copy)]
pub struct Filtered<'a> {
    pub graph: &'a Graph,
    pub keep: LabelSet,
}
impl Succ for Filtered<'_> {
    fn nodes(&self) -> usize {
        self.graph.vertices() as usize
    }
    fn slots(&self, v: usize) -> usize {
        self.graph.range(v as u32).len()
    }
    fn nth(&self, v: usize, slot: usize) -> Option<usize> {
        let i = self.graph.range(v as u32).start + slot;
        self.graph.labels(i).meets(self.keep).then(|| self.graph.target(i) as usize)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Components {
    pub comp: Vec<u32>,
    pub count: u32,
    pub size: Vec<u32>,
    pub self_loop: Vec<bool>,
}
impl Components {
    #[must_use]
    pub fn is_cyclic(&self, c: u32) -> bool {
        self.size[c as usize] > 1 || self.self_loop[c as usize]
    }
    #[must_use]
    pub fn on_cycle(&self, v: usize) -> bool {
        self.is_cyclic(self.comp[v])
    }
    #[must_use]
    pub fn any_cycle(&self) -> bool {
        (0..self.count).any(|c| self.is_cyclic(c))
    }
    #[must_use]
    pub fn members(&self) -> (Vec<u32>, Vec<usize>) {
        let mut off = vec![0usize; self.count as usize + 1];
        for &c in &self.comp {
            off[c as usize + 1] += 1;
        }
        for i in 0..self.count as usize {
            off[i + 1] += off[i];
        }
        let mut next = off.clone();
        let mut flat = vec![0u32; self.comp.len()];
        for (v, &c) in self.comp.iter().enumerate() {
            flat[next[c as usize]] = u32::try_from(v).expect("nodes fit in u32");
            next[c as usize] += 1;
        }
        (flat, off)
    }
}
const UNSEEN: u32 = u32::MAX;
#[must_use]
pub fn tarjan(g: &impl Succ) -> Components {
    let n = g.nodes();
    let mut index = vec![UNSEEN; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut comp = vec![UNSEEN; n];
    let mut self_loop_node = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut call: Vec<(usize, usize)> = Vec::new();
    let mut next_index = 0u32;
    let mut count = 0u32;
    let mut size: Vec<u32> = Vec::new();
    for root in 0..n {
        if index[root] != UNSEEN {
            continue;
        }
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;
        call.push((root, 0));
        while let Some(&(v, slot)) = call.last() {
            if slot < g.slots(v) {
                if let Some(frame) = call.last_mut() {
                    frame.1 += 1;
                }
                let Some(w) = g.nth(v, slot) else { continue };
                if w == v {
                    self_loop_node[v] = true;
                }
                if index[w] == UNSEEN {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(parent, _)) = call.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut members = 0u32;
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        comp[w] = count;
                        members += 1;
                        if w == v {
                            break;
                        }
                    }
                    size.push(members);
                    count += 1;
                }
            }
        }
    }
    let mut self_loop = vec![false; count as usize];
    for v in 0..n {
        if self_loop_node[v] {
            self_loop[comp[v] as usize] = true;
        }
    }
    Components { comp, count, size, self_loop }
}
