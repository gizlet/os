# Panfrost / Bifrost Mesa patches — credits and license

These MIT-licensed patches (matching upstream Mesa) address Bifrost
register allocator scalability bugs in Mesa 26.3.2 affecting large
GLES3 shaders (such as Godot 4's lighting/shadow ubershaders) on
Mali-G31 (RK3326 and Allwinner H700):

- `001` — Backport of upstream Mesa MR !46781 (`578230f6`, Yang Siyuan): store spilled PHI results directly along each incoming predecessor edge with parallel-copy overlap preloading, eliminating cross-predecessor LCRA interference union and spill-loop blowup
- `002` — Gizlet: replace `O(I × N)` dense liveness scans in `bi_mark_interference()` with an exact `O(1)` sparse live set, solve `lcra_solve()` in a single bit-parallel 64-bit pass, and reuse a single `memcmp` scratch buffer in `bi_compute_liveness_ra()`
