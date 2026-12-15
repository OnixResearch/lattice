# Spec: Matrix Fan-Out & Node Cache

- Identical matrix inputs MUST expand to bit-for-bit identical `workflow_revision` digests.
- Cached node replays MUST invalidate immediately whenever any declared input digest or pinned tool binary BLAKE3 changes.
