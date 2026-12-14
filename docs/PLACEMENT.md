# Placement rules

The gap between measured time and the fabric bound comes from how finely
work is divided, not from compute. ATEN therefore places work at the
coarsest unit whose intermediate state stays on one node.

1. **Place a signature whole.** A signature is one wave of jobs on one
   node; splitting it would ship chain state between nodes on every level.
2. **Split key generation at leaves.** Each node builds a contiguous leaf
   range and returns only its subtree root; the orchestrator merges the
   roots once.
3. **Rotate a tree.** The successor tree is built on the node that is not
   signing, so building never competes with signing for a ring.
4. **Audit across nodes.** A node's signatures are re-verified on the other
   node, never on itself.
5. **Decide once per operation type.** The rule is applied when an
   operation type is configured, never per request, so placement adds no
   per-request cost.

With two nodes this gives 1.98× signing throughput and 27.5 ms LMS key
generation at h=6, against 1.26 s for level-granular division.
