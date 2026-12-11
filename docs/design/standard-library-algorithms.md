# Design: algorithms in the standard library

Status: **accepted** (Simon answered Q41–Q47 in Iteration 15). Companion to
[`standard-library.md`](standard-library.md), which covers I/O, formats and services. This document covers
the algorithms: every one a programmer would otherwise copy from a blog post or pull in a package for.
Questions continue the numbering at Q41.

## Why

A batteries-included library is not only I/O and formats. Programs also need to sort, search, find paths,
compare strings, compress, cluster, fit and transform. In other ecosystems each of these is a package
(`networkx`, `rapidfuzz`, `zstandard`, `scikit-learn`, `petgraph`, `strsim`), or a hand-written version
with bugs nobody reviews. In Writ they are in `std`, written in Writ, with their defining properties as
contracts.

Sources checked for coverage:

* the 100-algorithm list Simon sent (every entry is mapped in [the checklist](#checklist-the-100-popular-algorithms));
* Wikipedia's *List of algorithms*, section by section ([coverage](#coverage-against-wikipedias-list-of-algorithms));
* the algorithm packages among the most downloaded on PyPI, crates.io, npm and Go
  (`standard-library.md`, [Coverage against popular packages](standard-library.md#coverage-against-popular-packages)).

## Principles

1. **The defining property is the contract.** A sort `ensures` its result is sorted and a permutation of
   its input. A shortest path `ensures` it starts and ends where asked, that each step is an edge, and that
   its cost is the sum of its edges. `writ verify` proves what it can; the rest is checked by `writ test`
   on every call and by property tests in `std`'s own suite.
2. **Generic over small interfaces.** Algorithms take `T: Ord`, `T: Eq + Hash` or a `Num` cost, so they
   work on any record that implements them, not only on `Int`.
3. **Graphs and trees can be implicit.** Graph algorithms take an `edges: fn(N) -> List<Edge<N>>` function,
   and tree walks take `children: fn(T) -> List<T>`. A grid, a game state or a file system is a graph
   without building one. A `Graph<N>` record exists for the explicit case.
4. **One obvious call, named variants for guarantees.** `items.sort()` is the default: stable, `O(n log n)`
   worst case. `Sort.heap`, `Sort.radix` and the others exist when a specific guarantee matters (in place,
   no comparisons, a bounded worst case) and for teaching. Each variant's `intent` says when to choose it.
5. **No hidden randomness or unbounded work.** Randomised algorithms take an `Rng` (seeded, pure;
   `std.random`) as a `var` parameter, so results are reproducible. Exponential searches (exact TSP, SAT,
   subgraph isomorphism, exact cover) take a `budget` and return `Result<_, Search.Exhausted>`.
6. **Complexity is part of the documentation.** Each `intent` states time and space. The tables below
   repeat them.
7. **Exact where possible.** Integer algorithms use unbounded `Int`. Float algorithms document their error
   (Kahan summation, condition numbers) and never hide a NaN: a NaN input is a contract violation where
   it would make the result meaningless.
8. **Written in Writ, all of it** (D101). The same code runs in `writ test` and compiled.

## Prerequisites in the language

| Need | Proposal | Question |
|---|---|---|
| Ordering | Prelude interface `Ord` with `compare(self, other) -> Ordering` (`Less`, `Equal`, `Greater`), implemented by `Int`, `Float` (total order, NaN last, as IEEE `totalOrder`), `String`, `Bool`, and derived structurally for records and enums like `ToData` (Q23). | Q41 |
| Equality and hashing | Prelude interfaces `Eq` and `Hash`, derived the same way. `Map` and `Set` keys need them. | Q41 |
| Numbers | Prelude interface `Num` (`zero`, `+`, `-`, `*`, `Ord`) for costs and weights: `Int`, `Float`, `Decimal`, `Ratio`. | Q41 |
| `Self` in interfaces | `compare(self, other: Self)` needs a `Self` type in interface signatures. | Q41 |

## Module map

```mermaid
flowchart TB
    subgraph seq[Sequences: P0-P1]
        sort[sort: default + named variants]
        search[search: binary, select, k-way merge]
        combi[combinatorics: permutations, combinations, shuffle]
    end
    subgraph structures[Data structures: P0-P2]
        coll[collections: heaps, tries, trees, union-find]
        prob[sketch: Bloom, HyperLogLog, Count-Min, t-digest]
        spatial[spatial: k-d tree, R-tree, quadtree]
        cache[cache: LRU, LFU, TTL, ARC]
    end
    subgraph graphs[Graphs and trees: P0-P1]
        walk[tree: walks and folds]
        graph[graph: traversal, paths, flows, matching, MST]
    end
    subgraph text[Text: P0-P2]
        distance[text.distance: Levenshtein, Jaro-Winkler]
        tsearch[text.search: KMP, Aho-Corasick, suffix arrays]
        fuzzy[text.fuzzy, text.phonetic, text.stem]
        align[text.align: Needleman-Wunsch, Smith-Waterman]
        diff[diff: Myers, patience, histogram]
        parse[parse: combinators, Pratt, shunting-yard]
    end
    subgraph numbers[Numbers: P1-P2]
        nt[math.number: primes, modular, factoring]
        linalg[linalg: matrices and decompositions]
        numeric[numeric: roots, integrals, ODEs, interpolation]
        stats[stats: distributions, tests, regression]
        optimize[optimize: LP, SAT, metaheuristics, game search]
    end
    subgraph data[Bits and bytes: P0-P2]
        hash[hash + checksums]
        compress[compress: gzip zstd xz bzip2 brotli lz4 ...]
        codes[codes: Huffman, Reed-Solomon, QR]
        crypto[crypto]
    end
    subgraph applied[Applied: P2-P3]
        ml[ml: clustering, classifiers, PCA, networks]
        tensor[tensor: autodiff, layers, optimizers]
        signal[signal: FFT, filters, Kalman]
        image[image: codecs, transforms, edges]
        geometry[geometry + geo]
        dist[dist: clocks, CRDTs, consistent hashing, Raft]
        resilience[resilience: retry, backoff, rate limits, circuit breaker]
    end
    graph --> coll
    graph --> walk
    ml --> linalg & stats & optimize & spatial
    signal --> numeric
    image --> signal & geometry
    compress --> codes & hash
```

Tiers are as in `standard-library.md`: **P0** needed by most programs, **P1** parity with what people
install every day, **P2** complete coverage, **P3** later or niche.

---

## Sorting: `List` methods and `std.sort`

```writ
impl<T: Ord> List<T>
    pub fn sort(self) -> List<T>
        ensures result.is_sorted()
        ensures result.is_permutation_of(self)
        intent "Stable sort, O(n log n) worst case (Timsort: runs, galloping merges)."

    pub fn sort_by<K: Ord>(self, key: fn(T) -> K) -> List<T>
        ensures result.is_sorted_by(key)
        ensures result.is_permutation_of(self)
        intent "Stable sort by a key, computed once per item."

    pub fn is_sorted(self) -> Bool
        intent "Every item is at most the next one."
end impl
```

| Function | Algorithm | Time (worst) | Stable | Use it when | Tier |
|---|---|---|---|---|---|
| `list.sort()`, `sort_by`, `sort_desc` | Timsort | `O(n log n)` | yes | Always, unless a row below applies | P0 |
| `list.sort_unstable()` | Pattern-defeating quicksort (introsort family) | `O(n log n)` | no | Order of equal items does not matter; less memory | P1 |
| `Sort.merge(items)` | Top-down merge sort | `O(n log n)` | yes | Predictable time, teaching | P1 |
| `Sort.quick(items, var rng)` | Randomised quicksort, 3-way partition | `O(n²)`, expected `O(n log n)` | no | Teaching; duplicates-heavy data | P1 |
| `Sort.intro(items)` | Introsort | `O(n log n)` | no | Quicksort speed with a guarantee | P2 |
| `Sort.heap(items)` | Heapsort | `O(n log n)`, `O(1)` space | no | Memory bound | P1 |
| `Sort.insertion(items)` | Insertion sort | `O(n²)` | yes | Tiny or nearly sorted lists | P1 |
| `Sort.selection`, `Sort.bubble`, `Sort.cocktail`, `Sort.gnome`, `Sort.comb`, `Sort.shell`, `Sort.cycle`, `Sort.odd_even`, `Sort.pancake` | As named | `O(n²)` (`shell`: gap-dependent) | varies | Teaching, minimal writes (`cycle`) | P2 |
| `Sort.counting(items, range)` | Counting sort | `O(n + k)` | yes | Small integer keys | P1 |
| `Sort.radix(items)` | LSD radix sort (bytes; `Int`, `String`, `Bytes` keys) | `O(n · w)` | yes | Many integer or fixed-width keys | P1 |
| `Sort.bucket(items, buckets)` | Bucket sort | `O(n + k)` expected | yes | Uniform floats in a range | P2 |
| `Sort.patience(items)` | Patience sorting | `O(n log n)` | no | Also yields the longest increasing subsequence | P2 |
| `Sort.bitonic(items)` | Bitonic network | `O(n log² n)` | no | Data-independent comparisons (side channels) | P3 |
| `Sort.external(fs, path, ...)` | External k-way merge sort | `O(n log n)` I/O | yes | Data larger than memory | P2 |
| `Sort.topological(...)` | See graphs | | | | P0 |

Joke algorithms (bogosort, slowsort, stooge sort, spaghetti, bead sort) are not included: they have no use
that a row above does not serve better.

## Searching and selection: `std.search`

| Function | Algorithm | Time | Tier |
|---|---|---|---|
| `list.find(pred)`, `position(pred)` | Linear search | `O(n)` | P0 |
| `list.binary_search(x)` → `Search.Found(i)` or `Search.Insert(i)` | Binary search (`requires self.is_sorted()`) | `O(log n)` | P0 |
| `list.lower_bound(x)`, `upper_bound(x)`, `partition_point(pred)` | Binary search variants | `O(log n)` | P0 |
| `Search.exponential(items, x)` | Exponential (galloping) search | `O(log i)` | P2 |
| `Search.interpolation(items, x)` | Interpolation search | `O(log log n)` expected | P2 |
| `Search.jump`, `Search.fibonacci`, `Search.ternary(f, lo, hi)` | As named; ternary finds the extremum of a unimodal function | | P2 |
| `list.select(k)`, `list.median()` | Introselect (quickselect with median-of-medians fallback) | `O(n)` | P1 |
| `list.top(k)`, `bottom(k)` | Heap selection | `O(n log k)` | P0 |
| `Search.merge_sorted(lists)` | k-way merge with a heap | `O(n log k)` | P1 |
| `list.union_sorted`, `intersect_sorted`, `difference_sorted` | Linear merges | `O(n + m)` | P1 |
| `Search.max_subarray(items)` | Kadane | `O(n)` | P1 |
| `Search.cycle(start, next)` | Floyd's and Brent's cycle detection | `O(μ + λ)` | P2 |

```writ
impl<T: Ord> List<T>
    pub fn binary_search(self, target: T) -> Search.Position
        requires self.is_sorted()
        ensures match result
            case Search.Found(i) then self.at(i) == target
            case Search.Insert(i) then i >= 0 and i <= self.len()
        end match
        intent "Where target is, or where it would go to keep the list sorted. O(log n)."
end impl
```

## Combinatorics: `std.combinatorics`

| Function | Algorithm | Tier |
|---|---|---|
| `list.permutations()`, `combinations(k)`, `combinations_with_replacement(k)`, `product(other)`, `power_set()` | Lexicographic generation (`next_permutation`), Heap's algorithm, Steinhaus–Johnson–Trotter for adjacent swaps | P1 |
| `list.shuffle(var rng)`, `sample(k, var rng)`, `choose(var rng)` | Fisher–Yates; reservoir sampling (Algorithm R, L) | P0 |
| `Combinatorics.binomial(n, k)`, `factorial`, `catalan`, `stirling2`, `bell`, `partitions(n)` | Exact, unbounded `Int` | P1 |
| `Combinatorics.gray_code(bits)`, `nth_permutation`, `rank_permutation` | Gray code; factorial number system | P2 |
| `Combinatorics.derangements`, `necklaces`, `integer_partitions`, `set_partitions` | Generation | P3 |

Generators return lazy `Seq<T>` once it exists (`standard-library.md`), since `permutations` of 12 items
is 479 million lists. Until then they take a `limit` and a fold-style callback.

---

## Data structures: `std.collections`, `std.sketch`, `std.spatial`, `std.cache`

`std.collections` in `standard-library.md` already has `List`, `Map`, `Set`, `SortedMap`, `SortedSet`,
`Deque`, `Heap` and `Counter`. Added here:

| Type | Purpose | Operations and complexity | Tier |
|---|---|---|---|
| `IndexedHeap<K, P>` | Priority queue with `decrease_key` (Dijkstra, Prim, A*) | `push`, `pop`, `change` in `O(log n)` | P0 |
| `DisjointSet<T>` | Union-find with path compression and union by rank | `union`, `find`, `same` in `O(α(n))` | P0 |
| `Trie<V>` | Prefix tree over `String` keys | `insert`, `get`, `with_prefix`, `longest_prefix` | P1 |
| `RadixTree<V>` | Compressed trie (routers use one) | as `Trie`, less memory | P1 |
| `BitSet` | Dense set of small integers | `O(1)` membership, word-parallel set operations | P1 |
| `RingBuffer<T>` | Bounded FIFO that overwrites the oldest | `push`, `iter` | P1 |
| `MultiMap<K, V>`, `BiMap<K, V>` | Several values per key; two-way map | | P1 |
| `IntervalTree<T>` | Overlap queries on intervals | `O(log n + k)` | P2 |
| `SegmentTree<T>`, `FenwickTree` | Range queries and point updates over a monoid | `O(log n)` | P2 |
| `Rope` | Text with cheap edits in the middle (editors) | `O(log n)` insert and delete | P2 |
| `SkipList<K, V>` | Ordered map with simple concurrent variants | `O(log n)` expected | P3 (the `SortedMap` B-tree covers the use) |
| `SortedMap` internals | B-tree (cache-friendly), as Rust and Go's `btree` do | `O(log n)` | P0 |
| `Graph<N, E>` | Adjacency lists, directed or not; see graphs | | P0 |

Persistent structures: `List`, `Map` and `Set` are immutable values updated in place when unique (codegen
memory model). When a value is shared, `Map` falls back to a hash array mapped trie (HAMT) so a copy is
`O(log n)`, not `O(n)`.

**Probabilistic sketches** (`std.sketch`), for big data in small memory:

| Type | Answers | Tier |
|---|---|---|
| `BloomFilter<T: Hash>` | "Possibly in the set" or "definitely not", with a chosen false-positive rate | P1 |
| `CuckooFilter<T: Hash>` | Same, with deletion | P2 |
| `HyperLogLog<T: Hash>` | Approximate count of distinct items (HLL++) | P1 |
| `CountMinSketch<T: Hash>` | Approximate frequencies; heavy hitters | P2 |
| `TDigest` | Streaming quantiles (p50, p99) for metrics | P1 |
| `MinHash`, `SimHash` | Set and document similarity; near-duplicate detection | P2 |
| `ApproximateCounter` | Morris counter | P3 |

**Spatial indexes** (`std.spatial`):

| Type | Queries | Tier |
|---|---|---|
| `KdTree<P>` | Nearest neighbour, k nearest, radius | P1 |
| `RTree<T>` | Bounding-box search over rectangles (maps, GIS) | P1 |
| `QuadTree<T>`, `Octree<T>` | Region queries, collision broad phase | P2 |
| `Geohash` | See `std.geo` | P1 |
| `BallTree<P>`, `VpTree<P>` | Nearest neighbour in metric spaces (e.g. edit distance) | P2 |
| `Lsh` | Locality-sensitive hashing for approximate nearest neighbours | P3 |

**Caches** (`std.cache`): pure values that a function threads through, or a `Cache` capability for shared
use. Policies are the page-replacement algorithms:

| Policy | Notes | Tier |
|---|---|---|
| `Cache.lru(capacity)` | Least recently used | P0 |
| `Cache.ttl(capacity, time_to_live)` | Expiry by `Clock` | P0 |
| `Cache.lfu(capacity)` | Least frequently used, `O(1)` | P1 |
| `Cache.arc(capacity)`, `Cache.two_q`, `Cache.clock`, `Cache.fifo`, `Cache.random` | ARC, 2Q, CLOCK, FIFO, random | P2 |
| `memo(f)` | Memoises a pure function (dynamic programming, top-down) | P0 |

---

## Trees: `std.tree`

Any value with children is a tree: give `children: fn(T) -> List<T>`.

```writ
pub fn pre_order<T>(root: T, children: fn(T) -> List<T>) -> List<T>
    ensures result.len() >= 1 and result.at(0) == root
    intent "Each node before its children, depth first. O(n)."
```

| Function | Algorithm | Tier |
|---|---|---|
| `Tree.pre_order`, `post_order`, `level_order` (BFS), `in_order` (binary) | Iterative walks: no stack overflow on deep trees | P0 |
| `Tree.fold(root, children, combine)` | Bottom-up fold (sizes, heights, sums) | P0 |
| `Tree.find`, `Tree.paths`, `Tree.depth`, `Tree.leaves` | | P0 |
| `Tree.map`, `Tree.filter` (on a `Tree.Node<T>` record) | Rebuilds | P1 |
| `Tree.lca(root, children, a, b)` | Lowest common ancestor: binary lifting, Tarjan's offline | P2 |
| `Tree.diff(old, new)` | Tree edit operations (Zhang–Shasha) | P3 |
| `Tree.zipper` | Navigation with edits (functional cursor) | P2 |
| `Tree.from_parents(map)`, `Tree.prufer_encode`, `prufer_decode` | Conversions | P2 |
| `Huffman.tree(frequencies)` | See codes | P1 |

`std.data` (`Data` values), `std.json`, `std.xml` and `std.html` expose their trees through
`children`, so `Tree.pre_order(doc, Data.children)` walks any document.

## Graphs: `std.graph`

### The shape

```writ
pub record Edge<N, C: Num>
    intent "An edge to `to`, costing `cost` to follow."
    to: N
    cost: C
end Edge

pub record Path<N, C: Num>
    intent "A walk through the graph: its nodes in order and its total cost."
    nodes: List<N>
    cost: C
    invariant self.nodes.len() >= 1
end Path

pub record Graph<N: Eq + Hash, C: Num>
    intent "An explicit graph: adjacency lists by node. Directed unless built with `undirected`."
    adjacency: Map<N, List<Edge<N, C>>>
end Graph
```

Every algorithm takes the edges as a function, so the same call works on an explicit `Graph`
(`graph.edges`) and on an implicit one:

```writ
pub fn a_star<N: Eq + Hash, C: Num>(
    start: N,
    is_goal: fn(N) -> Bool,
    edges: fn(N) -> List<Edge<N, C>>,
    estimate: fn(N) -> C,
) -> Option<Path<N, C>>
    ensures result.is_some() => result.unwrap().nodes.at(0) == start
    ensures result.is_some() => is_goal(result.unwrap().nodes.last())
    intent "Cheapest path to a goal. Optimal when `estimate` never overestimates (admissible). O(E log V)."

pub fn grid_path(grid: Grid<Bool>, from: Grid.Cell, to: Grid.Cell, moves: Grid.Moves) -> Option<Path<Grid.Cell, Int>>
    intent "Shortest path on a grid of open cells, by jump point search (A* that skips symmetric moves)."
```

Negative costs: Dijkstra and A* `require` `C`'s edges to be non-negative (checked per edge at runtime,
proved where the cost type is refined `where >= 0`). Bellman–Ford accepts negative edges and returns
`Err(Graph.NegativeCycle(cycle))` when there is one.

### Catalogue

| Family | Functions (algorithm) | Tier |
|---|---|---|
| Traversal | `bfs`, `dfs` (iterative), `reachable`, `iterative_deepening`, `bidirectional_bfs`, `lexicographic_bfs` | P0 |
| Order | `topological_sort` (Kahn; returns `Err(Cycle)` with the cycle), `is_acyclic` | P0 |
| Shortest paths, one source | `dijkstra`, `a_star`, `uniform_cost`, `bellman_ford`, `spfa` (queue-based Bellman–Ford), `dag_shortest_paths` | P0 (Dijkstra, A*, BFS) / P1 |
| Shortest paths, all pairs | `floyd_warshall`, `johnson` | P1 |
| Search variants | `best_first`, `beam_search(width)`, `ida_star`, `jump_point` (grids), `d_star_lite` (replanning), `k_shortest_paths` (Yen) | P1 / P2 |
| Spanning trees | `kruskal`, `prim`, `boruvka`, `reverse_delete`; `min_arborescence` (Chu–Liu/Edmonds) | P1 |
| Connectivity | `connected_components`, `strongly_connected` (Tarjan; Kosaraju too), `bridges`, `articulation_points`, `biconnected_components`, `condensation`, `transitive_closure`, `transitive_reduction` | P1 |
| Cycles | `find_cycle`, `all_simple_cycles` (Johnson, with a budget), `negative_cycle` | P1 |
| Flows and cuts | `max_flow` (Dinic; `edmonds_karp` and `ford_fulkerson` named too; `push_relabel`), `min_cut`, `min_cost_flow`, `global_min_cut` (Stoer–Wagner, Karger with an `Rng`) | P1 |
| Matching | `bipartite_matching` (Hopcroft–Karp), `assignment` (Hungarian, also in `optimize`), `max_matching` (Edmonds' blossom), `stable_matching` (Gale–Shapley) | P1 |
| Euler and Hamilton | `euler_path` (Hierholzer), `hamiltonian_path` (with a budget), knight's tour (Warnsdorff) as an example | P2 |
| Travelling salesman | `tsp_nearest_neighbour`, `tsp_two_opt`, `tsp_christofides` (metric), `tsp_held_karp` (exact, with a budget) | P2 |
| Vehicle routing | `clarke_wright` savings | P3 |
| Coloring and cliques | `greedy_coloring`, `dsatur`, `is_bipartite`, `max_clique` (Bron–Kerbosch with pivoting), `max_independent_set` (budget) | P2 |
| Isomorphism | `isomorphic` (VF2), `subgraph_isomorphic` (budget) | P3 |
| Centrality and ranking | `page_rank`, `hits`, `betweenness` (Brandes), `closeness`, `degree`, `eigenvector`, `trust_rank` | P1 (PageRank) / P2 |
| Communities | `louvain`, `label_propagation`, `girvan_newman`, `chinese_whispers`, `mst_clustering` | P2 |
| Layout | `force_directed` (Fruchterman–Reingold), `spectral_layout`, `layered` (Sugiyama, for DAGs), and `to_mermaid`, `to_dot` writers | P2 |
| Trees in graphs | `lca`, `tree_diameter`, `centroid_decomposition` | P2 |
| Random graphs | `erdos_renyi`, `barabasi_albert`, `watts_strogatz`, `grid`, `complete` (generators for tests) | P2 |

```writ
pub fn topological_sort<N: Eq + Hash>(nodes: List<N>, edges: fn(N) -> List<N>) -> Result<List<N>, Graph.Cycle<N>>
    ensures result.is_ok() => result.unwrap().is_permutation_of(nodes)
    intent "Nodes so that every edge goes forward (Kahn's algorithm), or a cycle that prevents it. O(V + E)."
```

---

## Text algorithms

### `std.text.distance`: string metrics

Every metric works on `String` (by Unicode scalar, or by grapheme with `by: Text.Graphemes`) and on any
`List<T: Eq>`.

```writ
pub fn levenshtein(a: String, b: String) -> Int where >= 0
    ensures result >= Math.abs(a.len() - b.len())
    ensures result <= Math.max(a.len(), b.len())
    ensures (result == 0) == (a == b)
    intent "Fewest single-character insertions, deletions and substitutions turning a into b. O(n·m) time, O(min(n, m)) space."

pub fn levenshtein_within(a: String, b: String, limit: Int where >= 0) -> Option<Int where >= 0>
    ensures result.is_some() => result.unwrap() <= limit
    intent "The distance if it is at most limit (Ukkonen's band): O(n·limit), for spelling suggestions."
```

| Function | Metric | Tier |
|---|---|---|
| `levenshtein`, `levenshtein_within` | Edit distance (Wagner–Fischer; Myers' bit-parallel for short strings) | P0 |
| `damerau_levenshtein`, `optimal_string_alignment` | With transpositions | P1 |
| `hamming` (`requires a.len() == b.len()`) | Substitutions only | P0 |
| `jaro`, `jaro_winkler` | Similarity for short names (0.0 to 1.0) | P1 |
| `lcs_length`, `lcs` | Longest common subsequence (Hirschberg for linear space) | P1 |
| `longest_common_substring` | Suffix automaton | P1 |
| `dice`, `jaccard`, `cosine` over n-grams; `trigram_similarity` | Set-based similarity | P1 |
| `indel`, `ratio`, `partial_ratio`, `token_sort_ratio`, `token_set_ratio` | The `rapidfuzz` / `fuzzywuzzy` family | P1 |

### `std.text.search`: finding patterns

| Function | Algorithm | Tier |
|---|---|---|
| `text.find(part)`, `find_all` | Two-way string matching (as glibc and Rust): `O(n + m)`, constant space | P0 |
| `Search.kmp(pattern)` | Knuth–Morris–Pratt, a reusable matcher | P1 |
| `Search.boyer_moore(pattern)`, `boyer_moore_horspool` | Skip tables for long patterns | P1 |
| `Search.rabin_karp(patterns)` | Rolling hash; many patterns of one length; plagiarism detection | P1 |
| `Search.aho_corasick(patterns)` | Many patterns at once, `O(n + matches)` | P0 |
| `Search.z_array(text)`, `prefix_function(text)` | Building blocks | P2 |
| `SuffixArray.new(text)` with `lcp`, `find`, `longest_repeated` | SA-IS construction, Kasai LCP | P1 |
| `SuffixAutomaton`, `SuffixTree` (Ukkonen) | Substring queries | P2 |
| `Search.palindromes(text)` | Manacher | P2 |
| `Search.bitap(pattern, errors)` | Approximate search with up to k errors | P2 |
| `Glob.matches(pattern, text)` | Wildcards (`*`, `?`, `[a-z]`, `**`), linear time | P0 (also `std.glob`) |

### `std.text.fuzzy`, `std.text.phonetic`, `std.text.stem`, `std.text.segment`

| Function | Purpose | Tier |
|---|---|---|
| `Fuzzy.rank(query, candidates)` | Interactive fuzzy finding, scored like `fzf` (subsequence with gap and boundary bonuses) | P1 |
| `Fuzzy.suggest(word, dictionary)` | "Did you mean": BK-tree or SymSpell over Damerau–Levenshtein | P1 |
| `Phonetic.soundex`, `metaphone`, `double_metaphone`, `nysiis`, `match_rating`, `daitch_mokotoff` | Sounds-alike keys | P2 |
| `Stem.porter`, `Stem.snowball(language)` | Word stems for search | P2 |
| `Text.graphemes`, `Text.words`, `Text.sentences` | Unicode segmentation (UAX #29) | P0 (`std.unicode`) |
| `Text.normalize(form)` | NFC, NFD, NFKC, NFKD | P0 (`std.unicode`) |
| `Text.collate(locale)` | Unicode collation algorithm (UCA) for sorting by language | P2 |
| `Text.bidi`, `Text.line_breaks` | Bidirectional text, line breaking (UAX #9, #14) | P2 |
| `Tokenizer.bpe(merges)`, `Tokenizer.train_bpe(corpus, size)` | Byte-pair encoding, as LLM tokenizers | P2 |
| `Text.slugify`, `Text.case(style)` | URL slugs; `snake_case`, `camelCase`, `kebab-case`, `Title Case` | P0 |
| `Text.lesk(word, context, senses)` | Word-sense disambiguation | P3 |

### `std.text.align` and `std.diff`

| Function | Algorithm | Tier |
|---|---|---|
| `Diff.lines(old, new)`, `Diff.items(old, new)` | Myers `O(ND)`, with `patience` and `histogram` variants for readable code diffs | P0 |
| `Diff.unified(...)`, `Diff.apply(patch)`, `Diff.merge3(base, ours, theirs)` | Unified format; patching; three-way merge | P1 |
| `Diff.words`, `Diff.chars` | Fine-grained, for review UIs | P1 |
| `Align.global(a, b, scoring)` | Needleman–Wunsch (Hirschberg for long inputs) | P2 |
| `Align.local(a, b, scoring)` | Smith–Waterman | P2 |
| `Align.dtw(a, b, distance)` | Dynamic time warping | P2 |

### `std.parse`: building parsers

| Function | Purpose | Tier |
|---|---|---|
| `Parse.*` combinators (`literal`, `regex`, `seq`, `choice`, `many`, `sep_by`, `map`, `label`) | Parser combinators with error positions and expected-token lists (`nom`, `pyparsing`, `parsimmon`) | P1 |
| `Parse.pratt(table)` | Pratt parsing for expressions with precedence | P1 |
| `Parse.shunting_yard(tokens, operators)` | Infix to postfix | P1 |
| `Parse.peg(grammar)` | PEG grammars with packrat memoisation | P2 |
| `Lexer.new(rules)` | Longest-match tokenizer from regexes | P1 |
| `Parse.earley(grammar)`, `Parse.cyk(grammar)` | Any context-free grammar, ambiguity included | P3 |
| `Automaton.nfa`, `dfa`, `determinize` (powerset), `minimize` (Hopcroft) | Finite automata, also used by `std.regex` | P3 |

---

## Number theory: `std.math.number`

| Function | Algorithm | Tier |
|---|---|---|
| `gcd`, `lcm`, `extended_gcd`, `mod_inverse` | Binary GCD; extended Euclid | P0 |
| `mod_pow`, `pow` | Exponentiation by squaring (Montgomery reduction for big moduli) | P0 |
| `is_prime(n)` | Deterministic Miller–Rabin below 2⁶⁴; Baillie–PSW above | P1 |
| `primes_below(n)`, `primes_in(lo, hi)` | Segmented sieve of Eratosthenes (Atkin and Sundaram named) | P1 |
| `factorize(n)` | Trial division, Pollard's rho (Brent), then ECM with a budget | P1 / P2 (ECM) |
| `crt(residues, moduli)` | Chinese remainder theorem | P1 |
| `mod_sqrt` | Tonelli–Shanks, Cipolla | P2 |
| `discrete_log` | Baby-step giant-step, Pollard's rho, Pohlig–Hellman | P2 |
| `totient`, `divisors`, `mobius` | | P2 |
| `fibonacci(n)`, `lucas(n)` | Fast doubling, exact | P1 |
| `Int` multiplication | Schoolbook, Karatsuba, Toom–Cook, then FFT (Schönhage–Strassen) by size | P0 (inside `Int`) |
| `Int.sqrt`, `Int.nth_root`, `Int.log` | Newton's method on integers | P0 |
| `continued_fraction`, `best_rational(x, max_denominator)` | Stern–Brocot | P2 |
| `Math.pi_digits(n)` | Chudnovsky with binary splitting | P3 |
| `lll(basis)` | Lattice reduction | P3 |
| Calendar algorithms: `Date.day_of_week` (Zeller / Doomsday), `Date.easter(year)` (Computus) | In `std.time` | P1 |

## Linear algebra: `std.linalg`

`Vector` and `Matrix` over `Float` (dense, row-major), and `Matrix<Ratio>` for exact work. Dimensions are
checked by contracts (`requires a.columns() == b.rows()`).

| Function | Algorithm | Tier |
|---|---|---|
| `+`, `-`, `*`, `transpose`, `dot`, `norm`, `outer`, `kron` | Blocked multiplication (Strassen above a threshold) | P1 |
| `solve(a, b)`, `inverse`, `determinant`, `rank` | LU with partial pivoting (Gaussian elimination); Gauss–Jordan | P1 |
| `lu`, `qr` (Householder), `cholesky`, `ldl` | Decompositions | P1 |
| `svd`, `pseudo_inverse`, `least_squares`, `condition_number` | Golub–Kahan SVD | P1 |
| `eigen_symmetric`, `eigen` | Jacobi and QR algorithm; power and inverse iteration; Rayleigh quotient; Lanczos and Arnoldi for large sparse | P1 / P2 |
| `Sparse` (CSR) with `conjugate_gradient`, `bicgstab`, `gauss_seidel`, `jacobi`, `sor` | Iterative solvers; Cuthill–McKee reordering | P2 |
| `tridiagonal_solve` | Thomas algorithm | P2 |
| `gram_schmidt`, `householder` | Orthogonalisation | P2 |
| `Matrix.freivalds_check(a, b, c, var rng)` | Probabilistic product check | P3 |
| `Quaternion`, `Affine2`, `Affine3` | Rotations and transforms (also `std.geometry`) | P1 |

N-dimensional arrays (the `numpy` use) are `std.array`: an `Array<T>` with a shape, element-wise
operations, broadcasting, slicing and reductions (`sum`, `mean`, `argmax`), backed by `linalg` for the
algebra. P2 (Q43).

## Numerical methods: `std.numeric`

| Function | Algorithm | Tier |
|---|---|---|
| `Numeric.sum(xs)` | Neumaier (improved Kahan) compensated summation; also pairwise | P0 |
| `root(f, lo, hi)` | Brent's method (bisection safety, inverse quadratic speed); `bisection`, `newton(f, df)`, `secant`, `halley`, `regula_falsi` (Illinois), `itp`, `ridders`, `muller` named | P1 |
| `integrate(f, lo, hi, tolerance)` | Adaptive Gauss–Kronrod; `trapezoid`, `simpson`, `romberg`, `gauss_legendre(n)`, `monte_carlo(var rng)`, `miser`, `vegas` | P1 / P2 |
| `derivative(f, x)` | Central differences with Richardson extrapolation | P1 |
| `ode(f, y0, t0, t1)` | Adaptive Runge–Kutta (Dormand–Prince 4(5)); `euler`, `rk4`, `backward_euler`, `bdf` (stiff), `verlet`, `leapfrog` (physics) | P1 / P2 |
| `Interpolate.linear`, `lagrange`, `newton`, `neville`, `cubic_spline`, `monotone_cubic` (PCHIP), `akima`, `hermite`, `bilinear`, `bicubic`, `lanczos` | | P1 |
| `Bezier.point` (De Casteljau), `BSpline.point` (De Boor), `catmull_rom` | Curves | P1 |
| `Polynomial` with `eval` (Horner), `roots` (companion matrix eigenvalues), `fit(points, degree)`, `derivative`, `divide` | | P1 |
| `pde_heat`, `finite_difference` helpers, `crank_nicolson`, `lax_wendroff` | Small PDE solvers on grids | P3 |
| `fast_marching(grid, sources)` | Eikonal equation (distance fields, path planning) | P3 |
| Special functions: `gamma`, `ln_gamma`, `beta`, `erf`, `erfc`, `bessel`, `zeta`, `lambert_w` | Lanczos approximation and series | P1 (gamma, erf) / P2 |
| `Math.sqrt`, `exp`, `ln`, `sin`... | Correctly rounded where practical (CORE-MATH style), so results are the same on every machine | P0 |

## Optimisation and search: `std.optimize`

| Family | Functions (algorithm) | Tier |
|---|---|---|
| One dimension | `minimize_scalar` (Brent), `golden_section` | P1 |
| Smooth, many dimensions | `minimize(f, x0)` (L-BFGS); `bfgs`, `newton`, `gradient_descent` (batch, stochastic, with momentum, Adam), `conjugate_gradient` | P1 |
| Derivative-free | `nelder_mead`, `powell`, `pattern_search` | P1 |
| Least squares and curve fitting | `curve_fit(model, points)` (Levenberg–Marquardt; Gauss–Newton named) | P1 |
| Linear programming | `linear_program(objective, constraints)` (revised simplex, Bland's rule; interior point later) | P1 |
| Integer programming | `integer_program` (branch and bound with cutting planes, a budget) | P2 |
| Classic problems | `knapsack_01` (DP), `knapsack_unbounded`, `knapsack_fractional` (greedy), `subset_sum`, `bin_packing` (first-fit decreasing), `interval_scheduling` (greedy), `assignment` (Hungarian), `job_sequencing`, `matrix_chain_order`, `coin_change` | P1 |
| Satisfiability | `sat(clauses)` (CDCL with watched literals; DPLL named), `Sat.cnf_from(expr)` (Tseitin) | P2 |
| Constraint satisfaction | `Csp` with domains and constraints: backtracking with MRV and forward checking, `ac3`, `min_conflicts` | P2 |
| Exact cover | `exact_cover` (Knuth's Algorithm X with Dancing Links); sudoku and n-queens as examples | P2 |
| Metaheuristics (all take `var rng` and a budget) | `simulated_annealing`, `genetic` (tournament, roulette, truncation selection; crossover; mutation), `differential_evolution`, `particle_swarm`, `ant_colony`, `tabu_search`, `hill_climbing` (random restarts), `cross_entropy`, `grasp`, `basin_hopping`, `harmony_search` | P2 |
| Game search | `minimax`, `alpha_beta` (with move ordering and transposition table: Zobrist hashing), `expectimax`, `mcts` (UCT), `negamax` | P2 |
| Generic search | `branch_and_bound(root, branch, bound, budget)`, depth-first branch and bound, `backtrack(state, choices, accept)` | P1 |
| Stopping problems | `Optimal.secretary(n)` (odds algorithm, Bruss) | P3 |
| Dynamic programming | Not one function: `memo` (`std.cache`) for top-down, and tabulation over `List`; the problems above are worked examples in `std`'s docs | P0 |

```writ
pub fn knapsack_01(items: List<Item>, capacity: Int where >= 0) -> List<Int where >= 0>
    ensures result.map(fn(i) do items.at(i).weight end fn).sum() <= capacity
    ensures result.is_strictly_increasing()
    intent "Indexes of the items to take for the greatest total value within capacity. O(n·capacity) time."
```

## Statistics and probability: `std.stats`

| Family | Functions | Tier |
|---|---|---|
| Descriptive | `mean`, `median`, `mode`, `variance` and `stdev` (Welford, one pass), `quantile(q, method)`, `iqr`, `skewness`, `kurtosis`, `geometric_mean`, `harmonic_mean`, `weighted_mean`, `z_scores`, `summary` | P0 |
| Relationships | `covariance`, `pearson`, `spearman`, `kendall`, `correlation_matrix` | P1 |
| Distributions (each with `pdf`/`pmf`, `cdf`, `quantile`, `sample(var rng)`, `mean`, `variance`) | `Normal`, `LogNormal`, `Uniform`, `Exponential`, `Gamma`, `Beta`, `ChiSquared`, `StudentT`, `F`, `Binomial`, `Poisson`, `Geometric`, `NegativeBinomial`, `Bernoulli`, `Categorical`, `Multinomial`, `Weibull`, `Cauchy`, `Laplace`, `Pareto`, `Zipf`, `Dirichlet`, `MultivariateNormal` | P1 |
| Sampling | Ziggurat (normal, exponential), Box–Muller, alias method (weighted choice), inverse transform, rejection sampling, stratified, reservoir | P1 |
| Tests (each returns statistic, p-value, and an effect size) | `t_test` (one, two, paired, Welch), `z_test`, `chi_squared` (goodness of fit, independence), `fisher_exact`, `mann_whitney_u`, `wilcoxon`, `kruskal_wallis`, `kolmogorov_smirnov` (one and two sample), `shapiro_wilk`, `anova` (one way), `levene`, `binomial_test` | P1 |
| Multiple testing | `bonferroni`, `holm`, `benjamini_hochberg` | P2 |
| Regression | `linear_regression` (OLS, with standard errors and R²), `polynomial`, `logistic` (IRLS), `ridge`, `lasso` (coordinate descent), `robust` (Huber), `theil_sen`, `ransac` | P1 / P2 |
| Resampling | `bootstrap(statistic, var rng)`, `permutation_test`, `jackknife`, confidence intervals | P1 |
| Time series | `moving_average`, `ewma`, `autocorrelation`, `seasonal_decompose`, `holt_winters`, `arima` (P3) | P2 |
| Markov chains and MCMC | `MarkovChain` (stationary distribution, simulation), `metropolis_hastings`, `gibbs`, `hamiltonian_monte_carlo`, `nested_sampling` | P2 / P3 |
| Hidden Markov models | `Hmm.viterbi`, `forward_backward`, `baum_welch` | P2 |
| Estimation | `expectation_maximization` (generic), `Kalman` (also `std.signal`), maximum likelihood with `optimize` | P2 |
| Bayesian | Conjugate updates (beta-binomial, normal-normal, gamma-Poisson), `naive_bayes` (see `ml`) | P2 |
| Evidence | Dempster–Shafer combination rule | P3 |
| Streaming | `TDigest`, `HyperLogLog` (`std.sketch`), `Welford` accumulator, `Ewma` | P1 |
| Utilities | `histogram(bins)` (Freedman–Diaconis, Sturges), `kde` (kernel density estimate), `ecdf`, `rank`, `normalize`, `standardize` | P1 |
| Variance algorithms | Welford online, two-pass, pairwise merge (Chan) for parallel data | P0 |

Every function `requires` the sample sizes it needs (`List<Float> where nonempty`; `len() >= 2` for
variance), so "mean of nothing" is a contract violation, not a NaN.

## Machine learning: `std.ml`

Classic machine learning, in Writ, for data that fits in memory: what people reach for `scikit-learn` for.
Deep learning is in too (Q44): `std.tensor` provides `Tensor<Float>` with reverse-mode automatic
differentiation, layers (dense, convolution, recurrent, attention, normalization, embedding), losses and
optimizers (SGD, Adam, AdamW), on the CPU first (P2). A GPU backend comes later (P3), once code generation
is mature; it is a design of its own. `Mlp` below is built on `std.tensor`.

| Family | Functions (algorithm) | Tier |
|---|---|---|
| Preparation | `train_test_split(var rng)`, `k_fold`, `stratified_k_fold`, `standard_scaler`, `min_max_scaler`, `one_hot`, `label_encoder`, `impute(mean or median)`, `polynomial_features` | P2 |
| Clustering | `kmeans` (Lloyd's, k-means++ seeding, mini-batch), `kmedoids` (PAM), `hierarchical` (single, complete, average, Ward linkage; dendrogram), `dbscan`, `hdbscan`, `optics`, `mean_shift`, `gaussian_mixture` (EM), `spectral`, `affinity_propagation`, `birch`, `fuzzy_c_means`, `canopy` | P2 |
| Dimensionality | `pca` (SVD), `kernel_pca`, `lda` (Fisher's linear discriminant), `ica` (FastICA), `nmf`, `truncated_svd`, `tsne`, `umap`, `mds`, `isomap`, `random_projection` | P2 / P3 (t-SNE, UMAP) |
| Classifiers and regressors | `knn` (k-d or ball tree), `naive_bayes` (Gaussian, multinomial, Bernoulli), `decision_tree` (CART; ID3 and C4.5 named), `random_forest`, `extra_trees`, `gradient_boosting` (histogram-based, like LightGBM), `adaboost`, `svm` (SMO; linear, RBF, polynomial kernels), `logistic_regression`, `linear_regression`, `ridge`, `lasso`, `elastic_net`, `perceptron`, `sgd` | P2 |
| Ensembles | `bagging`, `voting`, `stacking` | P2 |
| Neural networks | `std.tensor` (above); `Mlp` with dense layers, activations (ReLU, sigmoid, tanh, softmax), losses, backpropagation, SGD/momentum/Adam, batch normalization, dropout, early stopping | P2 |
| Other networks | `SelfOrganizingMap` (Kohonen), `Hopfield`, `RbfNetwork` | P3 |
| Association rules | `apriori`, `fp_growth`, `eclat`, rules with support, confidence, lift | P2 |
| Recommendation | `matrix_factorization` (ALS), `item_similarity` (cosine), `collaborative_filtering` | P3 |
| Reinforcement learning | `q_learning`, `sarsa`, `td_lambda` (tabular), multi-armed bandits (epsilon-greedy, UCB1, Thompson sampling) | P3 (bandits P2) |
| Anomaly detection | `isolation_forest`, `local_outlier_factor`, `z_score`, `median_absolute_deviation` | P2 |
| Metrics | `accuracy`, `precision`, `recall`, `f1`, `confusion_matrix`, `roc_auc`, `pr_auc`, `log_loss`, `mse`, `mae`, `r2`, `silhouette`, `adjusted_rand_index`, `ndcg` | P2 |
| Model selection | `grid_search`, `random_search(var rng)`, `cross_validate`, `learning_curve` | P2 |
| Persistence | Models are records, so they save and load through `std.data` and any format | P2 |

A model is a record with `fit` and `predict`; `fit` returns a new fitted model, since values are immutable.

## Signal processing: `std.signal`

| Function | Algorithm | Tier |
|---|---|---|
| `fft`, `ifft`, `rfft`, `irfft` | Cooley–Tukey radix-2 and mixed radix; Bluestein for any length (Rader, prime-factor named) | P1 |
| `dct`, `idct`, `mdct` | Via FFT | P2 |
| `convolve`, `correlate` | Direct for short kernels, FFT (overlap-add) for long | P1 |
| `Window.hann`, `hamming`, `blackman`, `kaiser`, `tukey` | | P1 |
| `Filter.fir(taps)`, `Filter.design_lowpass`, `butterworth`, `chebyshev`, `biquad` (low, high, band, notch, peak), `filtfilt` | | P2 |
| `goertzel(frequency)` | One frequency bin (DTMF tones) | P2 |
| `spectrogram`, `stft`, `welch_psd` | | P2 |
| `resample(rate)`, `decimate`, `interpolate` | Polyphase | P2 |
| `Kalman`, `ExtendedKalman`, `alpha_beta_filter` | State estimation | P2 |
| `find_peaks`, `zero_crossings`, `envelope` (Hilbert) | | P2 |
| `wavelet(Haar, Daubechies)`, `dwt`, `idwt` | | P3 |
| `median_filter`, `savitzky_golay`, `moving_average` | Smoothing | P2 |
| `Audio.mu_law`, `a_law`, `Audio.wav` codec, `Audio.lpc` | Telephony encodings, WAV files, linear prediction | P2 / P3 |
| `karplus_strong`, oscillators | Synthesis | P3 |

## Images: `std.image`

Revises the "image codecs" non-goal of `standard-library.md`: `pillow` is in PyPI's top 50, so decoding,
encoding and transforming images is common enough for `std` (Q45).

| Family | Functions | Tier |
|---|---|---|
| Codecs | PNG (read and write, with zlib from `std.compress`), JPEG (baseline and progressive read; baseline write), GIF (read, write, animation), BMP, QOI, WebP (lossless and lossy read; lossless write), ICO, PPM; AVIF and HEIC later | P2 |
| Pixels | `Image<Rgba8>`, `Image<Gray8>`, `Image<RgbF32>`; color spaces (sRGB, linear, HSV, HSL, Lab, YCbCr), alpha compositing (Porter–Duff) | P2 |
| Geometry | `crop`, `resize` (nearest, bilinear, bicubic, Lanczos, area), `rotate`, `flip`, `affine`, `perspective`, `seam_carve` | P2 |
| Filters | `convolve(kernel)`, `gaussian_blur` (separable), `box_blur`, `sharpen` (unsharp mask), `median`, `bilateral` | P2 |
| Analysis | `histogram`, `equalize`, `clahe`, `threshold` (Otsu, adaptive), `sobel`, `canny`, `hough_lines`, `hough_circles`, `harris_corners`, `connected_components`, `flood_fill`, `distance_transform`, `morphology` (erode, dilate, open, close), `watershed`, `region_growing`, `contours` (marching squares) | P2 / P3 |
| Dithering and quantisation | `floyd_steinberg`, `ordered` (Bayer), `atkinson`, `median_cut`, `octree_quantize` | P2 |
| Hashing and comparison | `average_hash`, `difference_hash`, `perceptual_hash`, `ssim`, `psnr` | P2 |
| Drawing | `line` (Bresenham; Xiaolin Wu anti-aliased), `circle` (midpoint), `polygon` (scanline fill), `bezier`, text with a bitmap font | P2 |
| Feature detection | SIFT, SURF, ORB, template matching | P3 |
| Codes | `Qr.encode(text)` and `Qr.decode(image)` (Reed–Solomon from `std.codes`), barcodes (Code 128, EAN-13) | P2 |

## Geometry: `std.geometry` and `std.geo`

| Family | Functions (algorithm) | Tier |
|---|---|---|
| Primitives | `Point2`, `Vector2`, `Point3`, `Vector3`, `Segment`, `Ray`, `Line`, `Circle`, `Rect`, `Box3`, `Polygon`, `Triangle`; robust `orientation` (adaptive-precision predicates, so results are exact) | P1 |
| Measures | `area` (shoelace), `perimeter`, `centroid`, `distance` (point–segment, segment–segment), `is_convex`, `winding_number` | P1 |
| Queries | `point_in_polygon` (winding number and ray casting), `segments_intersect`, `all_intersections` (Bentley–Ottmann; Shamos–Hoey for "any") | P1 |
| Hulls | `convex_hull` (Andrew's monotone chain; Graham scan, Jarvis march, Quickhull, Chan named), `convex_hull_3d` (Quickhull) | P1 / P2 |
| Proximity | `closest_pair` (divide and conquer), `nearest` (via `std.spatial`), `rotating_calipers` (diameter, width, minimum bounding rectangle), `smallest_enclosing_circle` (Welzl) | P2 |
| Triangulation | `triangulate_polygon` (ear clipping; monotone decomposition), `delaunay` (Bowyer–Watson; constrained Delaunay), `voronoi` (Fortune's sweep), `refine` (Ruppert, Chew) | P2 |
| Clipping and booleans | `clip_polygon` (Sutherland–Hodgman), `polygon_union`, `intersection`, `difference` (Vatti / Martinez–Rueda), `clip_line` (Cohen–Sutherland, Liang–Barsky), `offset` (buffer) | P2 |
| Simplification | `simplify` (Ramer–Douglas–Peucker; Visvalingam–Whyatt), `smooth` (Chaikin, Laplacian) | P1 |
| Registration | `icp(source, target)` (iterative closest point), `kabsch` (best rotation), `procrustes` | P2 |
| Transforms | `Affine2`, `Affine3`, `Quaternion` (`slerp`), projections | P1 |
| Collision | `aabb_overlap`, `sat` (separating axis), `gjk` and `epa`, `sweep_and_prune` | P2 |
| Isosurfaces | `marching_squares`, `marching_cubes` | P3 |
| Geo (`std.geo`) | `LatLon`, `haversine`, `vincenty` (WGS84), `bearing`, `destination`, `Geohash.encode`/`decode`/`neighbours`, `point_in_region`, GeoJSON (via `std.json`), Web Mercator tiles, `utm` | P1 |

## Hashing, checksums and codes

**Non-cryptographic hashes** (`std.hash`): CRC-8/16/32/32C/64 (table-driven and slicing-by-8), Adler-32,
Fletcher-16/32, FNV-1a (32, 64, 128), xxHash (XXH32, XXH64, XXH3), MurmurHash3, SipHash-1-3 (what `Map`
uses, keyed per program run against hash flooding), wyhash, Pearson, Zobrist (game states). P1.

**Distribution**: `ConsistentHash.ring(nodes, replicas)`, `rendezvous` (highest random weight),
`jump_consistent_hash(key, buckets)`, `maglev`. P1.

**Check digits and identifiers** (`std.validate`): Luhn (cards), Luhn mod N, Verhoeff, Damm, ISBN-10/13,
EAN/UPC, IBAN (mod 97), ISO 6346 containers. P1.

**Coding theory** (`std.codes`):

| Function | Algorithm | Tier |
|---|---|---|
| `Huffman.build(frequencies)`, `encode`, `decode`; `canonical` | Huffman (package-merge for length limits) | P1 |
| `Arithmetic`, `RangeCoder`, `Ans` (rANS, tANS) | Entropy coders, as zstd uses | P2 |
| `ReedSolomon.encode(data, parity)`, `decode` | Berlekamp–Massey, Chien search, Forney | P2 |
| `Hamming74`, `Bch`, `Crc` (as an error-detecting code) | | P2 |
| `Golomb`, `Rice`, `EliasGamma`, `EliasDelta`, `EliasOmega`, `Fibonacci`, `Unary`, `ExpGolomb`, `Varint`, `ZigZag` | Integer codes | P2 |
| `GrayCode`, `Base58`, `Base32Crockford`, `Bech32`, `Base85` | Encodings used by IDs and wallets | P1 |
| `Rle`, `Delta`, `DeltaOfDelta`, `Xor` (Gorilla floats) | Simple transforms, time series | P1 |
| `Bwt.forward`, `inverse`; `MoveToFront` | Burrows–Wheeler | P2 |
| `Convolutional.viterbi`, `turbo`, `ldpc` | Channel codes | P3 |

## Compression: `std.compress`

Simon asked for zstd and LZMA explicitly. All formats both compress and decompress (this revises "bz2 and xz
to read" in `standard-library.md`), all in Writ (D101).

```writ
pub enum Compress.Format
    intent "A compressed format with a standard container."
    Gzip
    Zlib
    Deflate
    Zstd
    Brotli
    Xz
    Lzma
    Bzip2
    Lz4
    Snappy
end Format

pub fn compress(data: Bytes, format: Compress.Format, level: Compress.Level) -> Bytes
    ensures Compress.decompress(result, format, limit: data.len()) == Ok(data)
    intent "Compress in one call. The round trip is the contract."

pub fn decompress(data: Bytes, format: Compress.Format, limit: Int where >= 0) -> Result<Bytes, Compress.Error>
    ensures result.is_ok() => result.unwrap().len() <= limit
    intent "Decompress, refusing output larger than limit (decompression bombs). Detects corruption by checksum."
```

| Format | Algorithms inside | Typical use | Tier |
|---|---|---|---|
| Deflate, zlib, gzip (RFC 1950–1952) | LZ77 + Huffman | HTTP, PNG, zip | P0 |
| Zstandard (RFC 8878) | LZ77 + FSE/tANS + Huffman; dictionaries | Modern default: logs, archives, caches | P0 |
| Brotli (RFC 7932) | LZ77 + context modelling + Huffman | HTTP | P1 |
| LZMA, xz | LZ77 + range coding with Markov models | Archives, `.tar.xz` | P1 |
| bzip2 | BWT + move-to-front + RLE + Huffman | Older archives | P1 |
| LZ4 (frame and block) | Fast LZ77 | Databases, real time | P1 |
| Snappy | Fast LZ77 | Protobuf, Parquet, Kafka | P2 |
| LZW | Dictionary coding | GIF, TIFF, legacy `.Z` | P2 (inside `std.image`) |
| LZ77, LZ78, LZSS | Named for teaching and custom formats | | P3 |
| PPM, context mixing | Highest ratios, slow | | P3 |

Streaming uses the fold-style and scoped APIs of Q29: `Compress.fold(chunks, format)`,
`fs.with_writer(path, Compress.Gzip, fn(w) do ... end fn)`. Archives (`zip`, `tar`) are in
`std.archive`.

## Cryptography algorithms: `std.crypto`

The algorithm list behind `standard-library.md`'s `std.crypto` and `std.tls`, all in Writ on
constant-time primitives (D101):

| Family | Algorithms | Tier |
|---|---|---|
| Hashes | SHA-256, SHA-384, SHA-512, SHA-512/256, SHA3-256/512, SHAKE128/256, BLAKE2b/s, BLAKE3; SHA-1 and MD5 for compatibility only (`Legacy.sha1`, marked in `intent`) | P1 |
| MACs | HMAC, Poly1305, KMAC, BLAKE3 keyed | P1 |
| Key derivation | HKDF, PBKDF2, scrypt, Argon2id; bcrypt for existing hashes | P1 |
| Password hashing | `Password.hash` (Argon2id, tuned), `Password.verify` (any of the above), constant time | P1 |
| AEAD | AES-128/256-GCM, ChaCha20-Poly1305, XChaCha20-Poly1305, AES-GCM-SIV | P1 |
| Block and stream (compatibility) | AES-CTR, AES-CBC (decrypt legacy data), ChaCha20 | P2 |
| Key exchange | X25519, ECDH P-256/P-384, ML-KEM (post-quantum, FIPS 203), hybrid X25519+ML-KEM | P1 / P2 |
| Signatures | Ed25519, ECDSA P-256/P-384 (deterministic, RFC 6979), RSA-PSS and PKCS#1 v1.5 (verify; sign for compatibility), ML-DSA (FIPS 204) | P1 / P2 |
| Encryption (public key) | RSA-OAEP, HPKE (RFC 9180) | P2 |
| Randomness | ChaCha20 DRBG seeded from the OS through `Random` | P0 |
| One-time passwords | HOTP, TOTP (RFC 4226, 6238) | P1 |
| Secret sharing | Shamir over GF(256) | P2 |
| Tokens | JWT, JWS, JWE, JWK (`std.jose`), PASETO | P1 |
| Encodings | PEM, DER/ASN.1, PKCS#8, SPKI, X.509 parsing and building, CSRs | P1 |
| Proof of work | Hashcash-style (rate limiting, anti-spam) | P3 |
| Broken, not provided | DES, RC4, Blowfish for new data, MD5 or SHA-1 for signatures | – |

## Distributed systems: `std.dist`

| Function | Purpose | Tier |
|---|---|---|
| `LamportClock`, `VectorClock`, `HybridLogicalClock` | Ordering events across processes | P2 |
| CRDTs: `GCounter`, `PNCounter`, `LwwRegister`, `OrSet`, `MvRegister`, `Rga` (sequences, collaborative text) | Merge without coordination | P2 |
| `Raft` (a state machine library: you supply transport and storage through capabilities) | Consensus | P3 |
| `Snowflake`, `Ulid`, `KSortable` IDs | Sortable unique IDs (with `uuid` v7) | P1 |
| `MerkleTree` | Anti-entropy, proofs of inclusion | P2 |
| `Gossip` (SWIM membership) | Cluster membership | P3 |

## Resilience: `std.resilience`

What every service needs around a call that can fail (`tenacity`, `backoff`, `cenkalti/backoff`,
`x/time/rate`, `p-retry`, `bottleneck`). Pure policies; waiting goes through `Clock` and `Tasks`.

| Function | Algorithm | Tier |
|---|---|---|
| `Retry.policy(attempts, backoff, retry_if)`, `Retry.run(policy, clock, f)` | Retry with a stop condition (attempts, deadline) and a predicate on the error | P0 |
| `Backoff.exponential(base, cap, jitter)`, `Backoff.constant`, `Backoff.fibonacci` | Full, equal and decorrelated jitter | P0 |
| `RateLimit.token_bucket`, `leaky_bucket`, `sliding_window`, `fixed_window`, `gcra` | Rate limiting (also behind `std.http` middleware) | P0 |
| `CircuitBreaker` | Closed, open, half-open states with a failure threshold | P1 |
| `Bulkhead`, `Semaphore` | Bounded concurrency (with `Tasks`) | P1 |
| `Hedge` | Hedged requests: a second try after a delay, first answer wins | P2 |

## Scheduling and time: `std.time`, `std.tasks`

| Function | Purpose | Tier |
|---|---|---|
| `Cron.parse(expr)`, `next(after)` | Cron expressions (Vixie and Quartz), as `croniter` | P1 |
| `Rrule` | iCalendar recurrence rules (RFC 5545), as `dateutil.rrule` | P2 |
| `Date.easter(year)`, `Date.day_of_week` | Computus; Zeller's congruence or Doomsday | P1 |
| `Schedule.edf`, `round_robin`, `shortest_job_first`, `rate_monotonic` | Scheduling algorithms over a list of jobs (simulation and planning, not the runtime's own scheduler) | P3 |
| `Debounce`, `Throttle` | For event streams (`lodash` favourites) | P1 |

---

## Checklist: the 100 popular algorithms

Every algorithm in the list Simon sent, and where it lives.

| # | Algorithm | Writ | Tier |
|---|---|---|---|
| 1 | Linear search | `list.find`, `list.position` | P0 |
| 2 | Binary search | `list.binary_search`, `lower_bound`, `upper_bound` | P0 |
| 3 | Bubble sort | `Sort.bubble` | P2 |
| 4 | Selection sort | `Sort.selection` | P2 |
| 5 | Insertion sort | `Sort.insertion` | P1 |
| 6 | Merge sort | `Sort.merge` (and inside `list.sort`, Timsort) | P1 |
| 7 | Quick sort | `Sort.quick(var rng)`; `list.sort_unstable` (pdqsort) | P1 |
| 8 | Heap sort | `Sort.heap` | P1 |
| 9 | Radix sort | `Sort.radix` | P1 |
| 10 | Depth-first search | `Graph.dfs`, `Tree.pre_order` | P0 |
| 11 | Breadth-first search | `Graph.bfs`, `Tree.level_order` | P0 |
| 12 | Dijkstra's algorithm | `Graph.dijkstra` | P0 |
| 13 | A* | `Graph.a_star`, `Graph.grid_path` | P0 |
| 14 | Bellman–Ford | `Graph.bellman_ford` | P1 |
| 15 | Floyd–Warshall | `Graph.floyd_warshall` | P1 |
| 16 | Kruskal's algorithm | `Graph.kruskal` | P1 |
| 17 | Prim's algorithm | `Graph.prim` | P1 |
| 18 | 0/1 knapsack | `Optimize.knapsack_01` | P1 |
| 19 | Greedy algorithm | A technique: `knapsack_fractional`, `interval_scheduling`, `Huffman.build`, `Graph.prim` are greedy; documented as a pattern | P1 |
| 20 | Dynamic programming | A technique: `memo` (`std.cache`) and worked examples | P0 |
| 21 | Hashing | `std.hash`, the `Hash` interface, `Map`, `Set` | P0 |
| 22 | Trie | `collections.Trie`, `RadixTree` | P1 |
| 23 | Bloom filter | `Sketch.BloomFilter` | P1 |
| 24 | B-tree | `SortedMap` and `SortedSet` are B-trees | P0 |
| 25 | R-tree | `Spatial.RTree` | P1 |
| 26 | PageRank | `Graph.page_rank` | P1 |
| 27 | RSA | `Crypto.Rsa` (OAEP, PSS) | P1 |
| 28 | K-means clustering | `Ml.kmeans` | P2 |
| 29 | Hierarchical clustering | `Ml.hierarchical` | P2 |
| 30 | Naive Bayes classifier | `Ml.naive_bayes` | P2 |
| 31 | K-nearest neighbours | `Ml.knn`, `Spatial.KdTree.nearest(k)` | P2 |
| 32 | Support vector machine | `Ml.svm` | P2 |
| 33 | Decision tree | `Ml.decision_tree` | P2 |
| 34 | Random forest | `Ml.random_forest` | P2 |
| 35 | Gradient boosting | `Ml.gradient_boosting` | P2 |
| 36 | Principal component analysis | `Ml.pca` | P2 |
| 37 | Apriori | `Ml.apriori` | P2 |
| 38 | Kruskal–Wallis test | `Stats.kruskal_wallis` | P1 |
| 39 | Expectation–maximization | `Stats.expectation_maximization`, `Ml.gaussian_mixture` | P2 |
| 40 | Monte Carlo method | `Numeric.integrate.monte_carlo`, `Stats` sampling, `Optimize.mcts` | P1 |
| 41 | Simulated annealing | `Optimize.simulated_annealing` | P2 |
| 42 | Genetic algorithm | `Optimize.genetic` | P2 |
| 43 | Ant colony optimization | `Optimize.ant_colony` | P2 |
| 44 | Particle swarm optimization | `Optimize.particle_swarm` | P2 |
| 45 | Backpropagation | `Ml.Mlp.fit` | P2 |
| 46 | Kohonen self-organizing map | `Ml.SelfOrganizingMap` | P3 |
| 47 | Hopfield network | `Ml.Hopfield` | P3 |
| 48 | Fisher's linear discriminant analysis | `Ml.lda` | P2 |
| 49 | Gaussian mixture model | `Ml.gaussian_mixture` | P2 |
| 50 | Fast Fourier transform | `Signal.fft` | P1 |
| 51 | Huffman coding | `Codes.Huffman` | P1 |
| 52 | LZW compression | `Codes.Lzw`, inside GIF in `std.image` | P2 |
| 53 | RSA digital signature | `Crypto.Rsa.sign_pss`, `verify` | P1 |
| 54 | Elliptic curve cryptography | `Crypto` Ed25519, ECDSA, X25519, ECDH | P1 |
| 55 | Cholesky decomposition | `Linalg.cholesky` | P1 |
| 56 | Levenshtein distance | `Text.Distance.levenshtein` | P0 |
| 57 | Fast marching method | `Numeric.fast_marching` | P3 |
| 58 | Expectimax | `Optimize.expectimax` | P2 |
| 59 | Lloyd's algorithm | `Ml.kmeans` (Lloyd iterations); `Geometry.lloyd_relax` for Voronoi relaxation | P2 |
| 60 | Canny edge detector | `Image.canny` | P2 |
| 61 | Mean shift | `Ml.mean_shift` | P2 |
| 62 | Gibbs sampling | `Stats.gibbs` | P2 |
| 63 | Bellman–Ford–Moore | `Graph.bellman_ford` (queue-based: `spfa`) | P1 |
| 64 | Fisher–Yates shuffle | `list.shuffle(var rng)` | P0 |
| 65 | EM for Gaussian mixture models | `Ml.gaussian_mixture` | P2 |
| 66 | Conjugate gradient | `Linalg.conjugate_gradient`, `Optimize.conjugate_gradient` | P2 |
| 67 | Dempster–Shafer theory | `Stats.Evidence.combine` | P3 |
| 68 | Gale–Shapley | `Graph.stable_matching` | P1 |
| 69 | Ford–Fulkerson (max flow) | `Graph.max_flow` (`ford_fulkerson`, `edmonds_karp`, Dinic) | P1 |
| 70 | Cocktail shaker sort | `Sort.cocktail` | P2 |
| 71 | "Ford–Bellman–Moore" (negative cycles) | `Graph.bellman_ford` returns `Err(NegativeCycle(cycle))`; `Graph.negative_cycle` | P1 |
| 72 | Minimum spanning tree clustering | `Graph.mst_clustering`, `Ml.hierarchical(single)` | P2 |
| 73 | Page replacement (LRU, FIFO) | `Cache.lru`, `fifo`, `clock`, `arc` | P0 / P2 |
| 74 | Depth-first branch and bound | `Optimize.branch_and_bound(order: DepthFirst)` | P1 |
| 75 | Hierarchical temporal memory | Not included: a research model without a stable specification. Packages can provide it. | – |
| 76 | Viterbi | `Stats.Hmm.viterbi`, `Codes.Convolutional.viterbi` | P2 |
| 77 | Simplex | `Optimize.linear_program` | P1 |
| 78 | Batch gradient descent | `Optimize.gradient_descent(batch)` | P1 |
| 79 | Forward–backward (Baum–Welch) | `Stats.Hmm.forward_backward`, `baum_welch` | P2 |
| 80 | Ramer–Douglas–Peucker | `Geometry.simplify` | P1 |
| 81 | Branch and bound | `Optimize.branch_and_bound` | P1 |
| 82 | Nelder–Mead | `Optimize.nelder_mead` | P1 |
| 83 | Metropolis–Hastings | `Stats.metropolis_hastings` | P2 |
| 84 | Smith–Waterman | `Text.Align.local` | P2 |
| 85 | Kolmogorov–Smirnov test | `Stats.kolmogorov_smirnov` | P1 |
| 86 | Expectation propagation | `Stats.expectation_propagation` for factor graphs of Gaussians | P3 |
| 87 | Vapnik–Chervonenkis dimension | Not an algorithm: a measure of model capacity, not computable in general. Covered in `std.ml`'s documentation. | – |
| 88 | Beam search | `Graph.beam_search(width)` | P1 |
| 89 | Cooley–Tukey FFT | `Signal.fft` | P1 |
| 90 | Knuth–Morris–Pratt | `Text.Search.kmp` | P1 |
| 91 | A* search | `Graph.a_star` (same as #13) | P0 |
| 92 | Gauss–Seidel | `Linalg.gauss_seidel` | P2 |
| 93 | Iterative closest point | `Geometry.icp` | P2 |
| 94 | Lagrange interpolation | `Numeric.Interpolate.lagrange` | P1 |
| 95 | SPFA (Bellman–Ford variant) | `Graph.spfa` | P1 |
| 96 | Skip list | `collections.SkipList` | P3 |
| 97 | Fisher's exact test | `Stats.fisher_exact` | P1 |
| 98 | Burrows–Wheeler transform | `Codes.Bwt`, inside bzip2 | P2 |
| 99 | Batch normalization | `Ml.Mlp` layer `BatchNorm` | P2 |
| 100 | Hough transform | `Image.hough_lines`, `hough_circles` | P2 |

98 of 100 are in `std`. The two exceptions are a research model (#75) and a theoretical measure (#87).

## Coverage against Wikipedia's *List of algorithms*

| Section | Covered by | Left out, and why |
|---|---|---|
| Combinatorial: general (cycle detection, stable matching, PRNGs) | `search.cycle`, `graph.stable_matching`, `std.random` (xoshiro256**, PCG, ChaCha; LCG and Mersenne Twister for reproducing other systems' sequences) | Blum Blum Shub, ACORN, lagged Fibonacci: no advantage today |
| Graph: all subsections (drawing, network theory, routing, search, subgraphs) | `std.graph` | General Problem Solver, SSS*, B*: historical |
| Sequences: approximate matching, selection, search, merging, permutations, alignment, sorting, subsequences, substrings | `std.sort`, `std.search`, `std.combinatorics`, `std.text.*` | Joke sorts; library sort, strand sort, postman sort, burstsort, flashsort: superseded by the rows above |
| Abstract algebra, computer algebra | – | Schreier–Sims, Todd–Coxeter, Buchberger, Risch, Knuth–Bendix: a computer algebra system, not `std` (P3, a package) |
| Geometry | `std.geometry` | Kirkpatrick–Seidel, cone algorithm, geometric hashing: specialised |
| Number theory | `std.math.number` | Quadratic and number field sieves, Shor: research-grade factoring |
| Numerical: ODEs, special functions, interpolation, linear algebra, Monte Carlo, integration, root finding | `std.numeric`, `std.linalg`, `std.stats` | Hardware division algorithms (SRT, Goldschmidt), CORDIC, BKM: the CPU does them |
| Optimisation: all subsections | `std.optimize` | Karmarkar, ellipsoid method: interior point covers them; harmony search kept only as P2 |
| Computational science: astronomy, bioinformatics, geoscience, linguistics, physics, statistics | `std.time`, `std.text.align`, `std.geo`, `std.text.stem`, `std.stats`, `std.ml` | Medicine (clinical protocols, not algorithms in this sense); BLAST and Velvet (bioinformatics packages); physics simulators beyond Verlet and Barnes–Hut (P3) |
| Computer graphics | `std.image`, `std.geometry` | Global illumination, ray tracing, shading: rendering engines are packages |
| Cryptography | `std.crypto` | Broken ciphers (DES, RC4, TEA) |
| Digital logic | – | Quine–McCluskey, Espresso: P3 |
| Machine learning | `std.ml`, `std.tensor` | GPU training until the GPU backend (Q44) |
| Programming language theory, parsing | `std.parse`, `std.graph` (C3 linearisation as an example) | Hindley–Milner, Rete, Chaitin, Sethi–Ullman: compiler internals |
| Quantum algorithms | – | No quantum hardware to run them on; a simulator is a package |
| Automata | `std.parse` (`Automaton`) | Tarski–Kuratowski |
| Coding theory, compression | `std.codes`, `std.compress`, `std.hash` | Lossy audio and video codecs (CELP, wavelet image compression, video): packages |
| Signal and image processing | `std.signal`, `std.image` | SIFT/SURF are P3; Gerchberg–Saxton, fast folding: specialised |
| Software engineering (caches, hashes, Unicode collation) | `std.cache`, `std.hash`, `std.text` | Xor swap, CHS conversion: obsolete |
| Database algorithms | `std.sql` engine internals (hash join, sort-merge join, ARIES-style recovery) | – |
| Distributed systems | `std.dist` | Paxos (Raft covers consensus), Chandy–Lamport snapshots, Bully election: P3 |
| Memory management | The runtime (reference counting, D096) | Not a library concern |
| Networking | `std.dist` (backoff, rate limits), `std.http` (Nagle off by default) | Luleå, Karn: routers and TCP stacks |
| Operating systems | `std.time` scheduling helpers (P3), `std.tasks` | Banker's, Dekker, Peterson, disk scheduling: OS internals |

## How `std` checks its own algorithms

```mermaid
flowchart LR
    impl[algorithm in Writ] --> contracts[contracts: the defining property]
    contracts --> verify[writ verify proves what it can]
    contracts --> props[property tests: random inputs, checked at runtime]
    impl --> vectors[reference vectors: RFC, NIST, Wycheproof, zstd and xz test corpora]
    impl --> oracle[oracles: a slow obvious version checks the fast one]
    impl --> bench[writ bench: complexity regressions]
```

* **Oracles.** Each fast algorithm has a slow obvious twin in `std`'s tests: Timsort against insertion
  sort, Dinic against Edmonds–Karp, Myers' bit-parallel Levenshtein against Wagner–Fischer. Property tests
  check that they agree.
* **Round trips** for every codec: `decompress(compress(x)) == x`, `decode(encode(x)) == x`, also as
  contracts.
* **Interoperability corpora.** Compression and image codecs are tested against files produced by the
  reference tools, in both directions.
* **Complexity.** `writ bench` (planned) runs each algorithm at growing sizes and fails if the measured
  growth exceeds the documented complexity.

## Roadmap

These steps slot into the S-steps of `standard-library.md`:

| Step | With | Contents |
|---|---|---|
| A1 | S1 (iteration 16) | Prelude interfaces `Ord`, `Eq`, `Hash`, `Num` (Q41); `List` sorting, searching and selection; `Search`; `Tree` walks; `memo`; `Levenshtein`, `hamming`; `gcd`, `mod_pow`. **Done in iterations 17–18 (D113, D115, D116):** `Self`, `Ord`, `Eq`, `Hash`, `sort`, `sort_by`, `is_sorted`, `lower_bound`, `upper_bound`, `Search.Position` and `binary_search`, `min`, `max`, `top`, `bottom`, `Text.levenshtein`, `Text.hamming`, `Math.gcd`, `Math.mod_pow`. **Left:** `Tree` walks, `memo`, `select`/`median`, heap-based `top`. A2 started in iteration 20 (D128): `Graph.bfs`, `dfs`, `dijkstra`, `a_star`, `distances`; iteration 21 (D132): `topological_sort`, `is_acyclic`, `connected_components`, `strongly_connected`, `SortedSet`; iteration 22 (D138): `DisjointSet`, `bellman_ford`, `spanning_forest`. |
| A2 | S2–S3 | `std.graph` P0 (BFS, DFS, topological sort, Dijkstra, A*, grid paths), `IndexedHeap`, `DisjointSet`, `Cache.lru`/`ttl`, `std.resilience` P0, `std.hash` (CRC, xxHash, SipHash), `Diff.lines`, `Glob`, deflate/gzip/zlib, zstd |
| A3 | S4 | Rest of `std.text.*` P1, `std.parse`, `std.stats` P1, `std.numeric` P1, `std.math.number` P1, `Trie`, sketches, spatial indexes |
| A4 | S5 | `std.graph` P1, `std.linalg`, `std.optimize` P1, Brotli, xz/LZMA, bzip2, LZ4, `std.codes` P1, `std.geometry` P1, `std.geo`, `std.signal` P1 |
| A5 | S6–S7 | P2 everywhere: `std.ml`, `std.image`, `std.array`, `std.dist`, metaheuristics, SAT/CSP, Reed–Solomon and QR codes |
| A6 | later | P3 |

## Questions

| # | Question | Options | Recommended |
|---|----------|---------|-------------|
| Q41 | Ordering, equality, hashing and numbers | **A.** Prelude interfaces `Ord`, `Eq`, `Hash`, `Num`, implemented by the compiler for records and enums (as Q23), with a `Self` type in interface signatures. **B.** Pass comparators and hash functions explicitly everywhere. | **Answered (Simon):** A. |
| Q42 | Named algorithm variants | **A.** One default per task plus named variants with stated guarantees (`Sort.heap`, `Graph.edmonds_karp`). **B.** Defaults only; variants belong to packages. | **Answered (Simon):** A. |
| Q43 | N-dimensional arrays (`numpy`) and data frames (`pandas`) | **A.** `std.array` (P2) and `std.frame` (P3) over `std.linalg`. **B.** Out of `std`. | **Answered (Simon):** A, `std.array` P2 and `std.frame` P3. |
| Q44 | Deep learning | **A.** Small MLPs in `std.ml` only; no tensors on GPU, no automatic differentiation. **B.** A full autodiff tensor library. | **Answered (Simon):** B, `std.tensor` with reverse-mode autodiff, CPU first (P2), GPU later (P3). |
| Q45 | Images | **A.** `std.image` with the common codecs and transforms (P2), revising the non-goal. **B.** Keep images out. | **Answered (Simon):** A. |
| Q46 | Exponential algorithms | **A.** A `budget` parameter and `Result<_, Search.Exhausted>`. **B.** Rely on the runtime's limits. | **Answered (Simon):** A. |
| Q47 | Floating-point reproducibility | **A.** Correctly rounded math functions, the same results on every machine. **B.** Platform `libm`. | **Answered (Simon):** A. |
