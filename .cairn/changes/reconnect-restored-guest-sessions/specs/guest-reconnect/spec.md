## ADDED Requirements

### Requirement: Restored guests reconnect only under a new epoch

r[lattice.guest_reconnect]
Lattice MUST admit a guest worker reconnect only with the exact attempt, fence, checkpoint identity and the restore epoch issued by the host shell. It MUST revoke the previous epoch's credentials before issuing new ones. It MUST report calls that were open at checkpoint time as uncertain and MUST NOT replay them.

#### Scenario: Restored guest reconnects

r[lattice.guest_reconnect.scenario.restored]
- GIVEN a guest restored from a recorded checkpoint with a new epoch
- WHEN the worker reconnects to the destination gateway
- THEN Lattice issues fresh epoch-scoped credentials
- AND reports any in-flight call as uncertain

#### Scenario: Duplicate source guest is refused

r[lattice.guest_reconnect.scenario.duplicate]
- GIVEN the source guest kept running after the checkpoint
- WHEN it attempts to reconnect with the previous epoch
- THEN Lattice refuses the reconnect
- AND issues no credential
