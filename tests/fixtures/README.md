# QSS fixtures

These are hand-authored bare JSON payloads for device-blind development. `about`,
`system_board`, `system_info`, `system_sensor`, `ports_statistics`, `ports_ddm`,
`lldp_neighbors`, and `lacp_info` follow the response shapes verified in
`REQUIREMENTS.md` §8. `ports_status`, `ports_cable`, `ports_fec`, `lacp_group`,
and `mac_fdb` use the candidate keyed-array shapes marked guessed in Phase 5.

Capture real payloads with `scripts/capture-fixtures.sh`, then copy the captured
endpoint JSON files over these fixtures and work through `docs/calibration.md`.
Fixtures are intentionally sanitized and contain no production MACs or serials.
