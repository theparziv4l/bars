# Task 18 report: whole-library import/export (rustabars/src/library.rs)

Status: DONE_WITH_CONCERNS (the flows duplication concern is resolved by fix round 1 below).

## Original report
Commit 9507c38 `feat(library): port whole-library import/export`. 14 tests in tests/library.rs
(roundtrip_all_bundled_files, import_appends_twice, missing_name_clean_error, bad_speed_profile_rejected,
unknown_keys_ignored_unicode_kept, f04_accepts_per_checklist_format, import_honors_flags_and_continues_order,
roundtrip_keeps_fields, flow_steps_resolve_library_items_only, flow_step_defaults_and_duplicate_names_last_wins,
bad_flow_is_rejected_and_rolls_back_everything, variables_upsert_by_key, rejects_non_object_and_bad_sections,
export_shape_and_key_order). Full cargo test and clippy -D warnings clean.

PARITY section 5 rows done: export whole library; import whole library; F4 (both formats); F6 (validation);
flows section (library items only, with warnings); variables upsert; round trip keeps fields; serde/defaults.

Design: `import(&mut Connection, &Value) -> Result<ImportReport>` runs in one transaction. Groups are
path-validated, then go through `checklists::import_checklists(None, ..)`. Flows resolve items by name among
library items (highest id wins), unresolved steps are skipped with a warning, the flow is still created.
Variables upsert by key through `variables::library_upsert`; an explicit `is_default_import` is applied via
`library_update`. Export combines `export_checklists(export_group_ids(None))`, `flows::export_flows(None, None)`
and variables ordered by key. F4: top-level `groups` without `checklists` is accepted.

Deviations: ImportReport has extra `warnings`; imported groups use the F10 order_index (max+1+i);
stricter than Python on malformed edge cases (F6); `description: null` variable stored as "".
No events emitted (no Bus access): the caller sends them after commit.

## Fix round 1
Issue: library.rs duplicated the flows insert logic (insert_flow/insert_step/parse_step/Lookup) and diverged
from flows::import_one (lenient coercion vs. rejection).

Fix:
- flows/mod.rs: added `pub(crate) fn import_one_in(c, project_id, flow, warnings) -> Result<i64>` (builds the
  Lookup, calls import_one, appends warnings, opens no transaction). `import_json` now calls it inside its own
  transaction; `import_file` is unchanged. `parse_step` became `pub(crate)` so library can validate steps.
  Flows' own lenient behavior is unchanged.
- library.rs: deleted the duplicated insert code (library_items, flag, json_field, insert_step, direct SQL).
  `import_flows` now runs `validate_flow` (F6 path-named checks: name, description, flags, flow_definition,
  tags, steps list, step objects, step fields via `flows::parse_step`) and then calls
  `flows::import_one_in(c, None, f, &mut report.warnings)`.
- Note: steps are now validated even when their item is unknown (previously only resolved steps were).
  Slightly stricter, consistent with F6.
- tests/library.rs: roundtrip_all_bundled_files now asserts report.items against the file's item count.

Result: cargo test all green (flows_crud and library included), clippy --all-targets -D warnings clean.
