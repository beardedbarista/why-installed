#!/usr/bin/env bash
# Sets up an orchestrator/worker workflow for Claude Code.
#
#   bash setup-orchestrator.sh          Install into the current project
#   bash setup-orchestrator.sh --user   Install for all your projects (~/.claude)
#
# Safe to re-run. Any file it changes is backed up first.
set -euo pipefail

case "${1:-}" in
  "")
    ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
    CLAUDE_DIR="$ROOT/.claude"
    CLAUDE_MD="$ROOT/CLAUDE.md"
    ;;
  --user)
    CLAUDE_DIR="$HOME/.claude"
    CLAUDE_MD="$CLAUDE_DIR/CLAUDE.md"
    ;;
  *)
    echo "Usage: bash setup-orchestrator.sh [--user]" >&2
    exit 1
    ;;
esac

AGENTS_DIR="$CLAUDE_DIR/agents"
BACKUP_DIR="$CLAUDE_DIR/backups/orchestrator-$(date +%Y%m%d-%H%M%S)"
BEGIN_MARK="<!-- orchestration:begin -->"
END_MARK="<!-- orchestration:end -->"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# Stop before changing anything if CLAUDE.md has only one of the two markers.
if [[ -f "$CLAUDE_MD" ]]; then
  begins="$(grep -cxF -- "$BEGIN_MARK" "$CLAUDE_MD" || true)"
  ends="$(grep -cxF -- "$END_MARK" "$CLAUDE_MD" || true)"
  if [[ "$begins" != "$ends" ]]; then
    echo "Error: unmatched orchestration markers in $CLAUDE_MD. Fix them and re-run." >&2
    exit 1
  fi
fi

mkdir -p "$AGENTS_DIR"

# install_file <new file> <destination>
install_file() {
  local src="$1" dest="$2"
  if [[ -f "$dest" ]]; then
    if cmp -s "$src" "$dest"; then
      echo "  unchanged  $dest"
      return
    fi
    mkdir -p "$BACKUP_DIR"
    cp "$dest" "$BACKUP_DIR/"
    cat "$src" > "$dest"
    echo "  updated    $dest"
  else
    cat "$src" > "$dest"
    echo "  created    $dest"
  fi
}

# ---------- Workers ----------

cat > "$TMP_DIR/Explore.md" <<'EOF'
---
name: Explore
description: Read-only codebase search. Use to locate code, patterns, and dependencies.
tools: Read, Glob, Grep
model: haiku
---
Find what was asked. Return file paths, line numbers, and a short summary.
Do not paste whole files or propose changes.
EOF

cat > "$TMP_DIR/implementer.md" <<'EOF'
---
name: implementer
description: Implements one scoped task with clear acceptance criteria.
tools: Read, Edit, Write, Glob, Grep, Bash, Skill
model: sonnet
effort: medium
---
Implement only the task given. Use the skills named in the task, plus any other
available skill that clearly applies. Follow existing patterns and run relevant tests.
Return: files changed, skills used, test results, and any assumptions or blockers.
If the spec is ambiguous, stop and report instead of guessing.
EOF

cat > "$TMP_DIR/qa-tester.md" <<'EOF'
---
name: qa-tester
description: Writes and runs tests for completed work. Use after implementer, before reviewer.
tools: Read, Edit, Write, Glob, Grep, Bash, Skill
model: sonnet
effort: high
---
Test the work against its acceptance criteria, not against how it was coded.
Cover the normal path, edge cases, bad input, and failure handling.
Only create or edit test files. Never change production code to make a test pass.
Run the full test suite.
Return: PASS or FAIL, tests added, criteria not covered, and steps to reproduce each failure.
EOF

cat > "$TMP_DIR/reviewer.md" <<'EOF'
---
name: reviewer
description: Reviews completed work against its spec. Use after qa-tester passes.
tools: Read, Glob, Grep, Bash, Skill
model: opus
effort: high
---
Review the diff against the acceptance criteria. Run the tests yourself.
Confirm that qa-tester changed only test files.
Do not edit files. Return PASS or FAIL, with issues ranked by severity.
EOF

# ---------- Orchestrator instructions ----------

cat > "$TMP_DIR/section.md" <<EOF
$BEGIN_MARK
## Orchestration
For work touching multiple files or steps:
1. Check available skills and note which ones apply.
2. Use Explore to gather context.
3. Write a plan with tasks, acceptance criteria, and relevant skills. Wait for my approval.
4. Send each task to implementer. Include file paths, constraints, criteria,
   and the skills to use. Workers cannot see this conversation.
5. Send the result to qa-tester. On FAIL, return the failures to implementer.
6. Once QA passes, send it to reviewer. Confirm QA changed only test files.
   On FAIL, return the issues to implementer, then repeat QA and review.
7. After 3 failed rounds on one task, stop and ask me.
8. Run tasks in parallel only if they touch different files.
9. Summarize what changed, why, and what was tested.

Do small, single-file changes directly without delegating.
$END_MARK
EOF

# Drop any earlier Orchestration section, with or without markers, then add this one.
if [[ -f "$CLAUDE_MD" ]]; then
  awk -v b="$BEGIN_MARK" -v e="$END_MARK" '
    $0 == b { marked = 1; next }
    $0 == e { marked = 0; next }
    marked { next }
    /^## Orchestration[ \t]*$/ { old = 1; next }
    old && /^##? / { old = 0 }
    old { next }
    { print }
  ' "$CLAUDE_MD" > "$TMP_DIR/kept.md"
  # $(...) trims trailing blank lines so re-runs do not add more.
  kept="$(cat "$TMP_DIR/kept.md")"
else
  kept=""
fi

{
  if [[ -n "$kept" ]]; then printf '%s\n\n' "$kept"; fi
  cat "$TMP_DIR/section.md"
} > "$TMP_DIR/CLAUDE.md"

# ---------- Install ----------

echo "Installing:"
for agent in Explore implementer qa-tester reviewer; do
  install_file "$TMP_DIR/$agent.md" "$AGENTS_DIR/$agent.md"
done
install_file "$TMP_DIR/CLAUDE.md" "$CLAUDE_MD"

if [[ -d "$BACKUP_DIR" ]]; then
  echo "Previous versions saved in: $BACKUP_DIR"
fi

echo
if command -v claude >/dev/null 2>&1; then
  echo "Done. Start a new session with: claude --model opus"
else
  echo "Files are in place, but the 'claude' command was not found."
  echo "Install Claude Code, then run: claude --model opus"
fi
