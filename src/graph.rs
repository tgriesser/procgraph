//! Small DAG helpers over adjacency lists where `deps[i]` lists the nodes `i` depends on.

/// Every node reachable from `roots` by following dependencies.
pub fn closure(roots: &[usize], deps: &[Vec<usize>]) -> Vec<bool> {
    let mut seen = vec![false; deps.len()];
    let mut stack = roots.to_vec();
    while let Some(n) = stack.pop() {
        if !std::mem::replace(&mut seen[n], true) {
            stack.extend(&deps[n]);
        }
    }
    seen
}

/// Returns one dependency cycle as a path that starts and ends on the same node.
pub fn find_cycle(deps: &[Vec<usize>]) -> Option<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Active,
        Done,
    }
    let mut mark = vec![Mark::New; deps.len()];
    let mut path = Vec::new();
    for start in 0..deps.len() {
        if mark[start] != Mark::New {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        mark[start] = Mark::Active;
        path.push(start);
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if let Some(&dep) = deps[node].get(*next) {
                *next += 1;
                match mark[dep] {
                    Mark::Active => {
                        let from = path.iter().position(|&n| n == dep).unwrap();
                        let mut cycle = path[from..].to_vec();
                        cycle.push(dep);
                        return Some(cycle);
                    }
                    Mark::New => {
                        mark[dep] = Mark::Active;
                        path.push(dep);
                        stack.push((dep, 0));
                    }
                    Mark::Done => {}
                }
            } else {
                mark[node] = Mark::Done;
                path.pop();
                stack.pop();
            }
        }
    }
    None
}

/// Layer of each node: 0 for nodes without dependencies, otherwise one more than the deepest
/// dependency. Requires an acyclic graph.
pub fn layers(deps: &[Vec<usize>]) -> Vec<usize> {
    fn visit(n: usize, deps: &[Vec<usize>], memo: &mut [Option<usize>]) -> usize {
        if let Some(l) = memo[n] {
            return l;
        }
        let l = deps[n]
            .iter()
            .map(|&d| visit(d, deps, memo) + 1)
            .max()
            .unwrap_or(0);
        memo[n] = Some(l);
        l
    }
    let mut memo = vec![None; deps.len()];
    (0..deps.len()).map(|n| visit(n, deps, &mut memo)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_and_layers() {
        let deps = vec![vec![], vec![0], vec![0], vec![1, 2], vec![]];
        assert_eq!(closure(&[3], &deps), vec![true, true, true, true, false]);
        assert_eq!(layers(&deps), vec![0, 1, 1, 2, 0]);
        assert_eq!(find_cycle(&deps), None);
    }

    #[test]
    fn detects_cycles() {
        let deps = vec![vec![2], vec![0], vec![1]];
        let cycle = find_cycle(&deps).unwrap();
        assert_eq!(cycle.first(), cycle.last());
        assert_eq!(cycle.len(), 4);
        assert_eq!(find_cycle(&[vec![0]]), Some(vec![0, 0]));
    }
}
