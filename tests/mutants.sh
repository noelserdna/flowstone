#!/bin/bash
# Removes, one at a time, something the store cannot do without, in a copy of the sources, and checks that the test
# battery notices. Usage: tests/mutants.sh.
set -u
SRC="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/flowstone-mutants.XXXXXX")"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$SRC/target/mutants}"
fail=0 count=0
mutate() { # name, test, file, then pairs of old and new text; each old one must be there exactly once
  local name="$1" test="$2" file="$3"
  shift 3
  count=$((count + 1))
  rm -rf "$WORK/m" && mkdir -p "$WORK/m"
  cp -R "$SRC/src" "$SRC/tests" "$SRC/Cargo.toml" "$SRC/Cargo.lock" "$SRC/rust-toolchain.toml" "$WORK/m/"
  python3 - "$WORK/m/$file" "$@" <<'EOF' || { echo "$name: patch did not apply"; exit 1; }
import sys
path, *pairs = sys.argv[1:]
text = open(path).read()
for old, new in zip(pairs[::2], pairs[1::2]):
    assert text.count(old) == 1, f"found {text.count(old)} times: {old}"
    text = text.replace(old, new)
open(path, "w").write(text)
EOF
  if (cd "$WORK/m" && cargo test --release --locked --lib ${JOBS:+-j "$JOBS"} "$test" >"$WORK/$name.log" 2>&1); then
    echo "MUTANT SURVIVED: $name ($test passed)"; fail=1
  elif grep -q '^test result: FAILED' "$WORK/$name.log"; then
    echo "caught: $name by $test"
  else
    # a build error or a missing cargo is not a caught mutant
    echo "MUTANT NOT RUN: $name (no test result)"; tail -20 "$WORK/$name.log"; fail=1
  fi
}

# Order of the writes
mutate log_removed_before_index crash_at_every_step src/compactor.rs \
  'let old_logs = self.index.first_log..first_log;' \
  'let old_logs = self.index.first_log..first_log;
        for log in old_logs.clone() {
            let path = log_path(&self.shared.dir, log);
            let _ = std::fs::remove_file(&path);
            step(&path, None);
        }'
mutate flush_not_durable crash_at_every_step src/log.rs \
  'step(&self.path, Some(self.len));' 'step(&self.path, None);'
mutate values_not_durable crash_at_every_step src/values.rs \
  'step(&self.path, Some(pos));' 'step(&self.path, None);'
mutate index_counts_unsynced_values index_counts_only_durable_values src/compactor.rs \
  'self.index.values = self.shared.values.durable();' \
  'self.index.values = std::fs::metadata(dir.join(crate::files::VALUES)).unwrap().len();'
mutate unknown_version_accepted refuses_what_it_does_not_know src/index.rs \
  'if rest[0] != VERSION {' 'if rest[0] > 100 {'

# Tables
mutate deletions_lost_in_table same_as_memory_with_tables src/compactor.rs \
  'slot.is_live() || tables.iter().any(|t| t.may_have(k))' 'slot.is_live() || (false && tables.is_empty() && k.is_empty())'
mutate deletions_lost_in_merge same_as_memory_with_tables src/compactor.rs \
  'slot.is_live() || older.iter().any(|t| t.may_have(k))' 'slot.is_live() || (false && older.is_empty() && k.is_empty())'
mutate merge_ignores_new_tables same_as_memory_with_tables src/compactor.rs \
  'let newer = self.index.tables.len() - tables.len();' 'let newer = 0;'

# Damage
mutate middle_of_log_dropped log_cut_or_damaged src/log.rs \
  'last: !more && !another,' 'last: more || another || true,'
mutate record_checksum log_cut_or_damaged src/log.rs \
  'if body_checksum(salt, h.record, body) == h.body_sum {' 'if body_checksum(salt, h.record, body) == h.body_sum || true {'
mutate torn_record_kept log_cut_or_damaged src/log.rs \
  'file.set_len(at as u64).map_err(on(&path))?;' ''
mutate value_checksum files_damaged src/values.rs \
  'if checksum(p.pos, &stored) != p.sum {' 'if false {'
mutate block_checksum files_damaged src/table.rs \
  'if checksum(block.pos, &stored) != block.sum {' 'if false {'
mutate guide_checksum files_damaged src/table.rs \
  'if checksum(number, &tail) != sum {' 'if false {'
mutate missing_values_ignored index_counts_only_durable_values src/disk.rs \
  'if !values.holds(p) {' 'if false {'

# Compression
mutate no_limit_when_unpacking compression src/compress.rs \
  'if size > limit {' 'if false && size > limit {'
mutate wrong_size_accepted compression src/compress.rs \
  '(written == size).then_some(out)' '(written <= size).then_some(out)'
mutate packed_over_the_limit compression src/compress.rs \
  'if data.len() > limit || max <= 4 {' 'if max <= 4 {'

# Threads
mutate flushes_overlap flush_waits_for_the_previous_one src/disk.rs \
  'let mut log = self.log.lock().unwrap();
        self.shared.check();' '' \
  'let mut pace = Pace::new(self.shared.options.flush_rate);' \
  'let mut log = self.log.lock().unwrap();
        let mut pace = Pace::new(self.shared.options.flush_rate);'
mutate failure_forgotten failed_flush src/disk.rs \
  'self.0.failed.store(true, Ordering::SeqCst);' 'self.0.failed.store(false, Ordering::SeqCst);'

rm -rf "$WORK"
echo "$count mutants"
exit $fail
