#!/bin/sh
# Reads GitHub's generated release notes on stdin and prints them grouped by
# conventional-commit type (feat, fix, docs, ...) instead of one flat list.
# Used by .github/workflows/release.yml; also fine to run by hand on any release.
awk '
function add(k, s) { bucket[k] = bucket[k] "- " s "\n" }
/^\* @.*first contribution/ { next }
/^\* / {
  line = substr($0, 3)
  if (match(line, /^[a-z]+!?: /)) {
    type = substr(line, 1, RLENGTH - 2); sub(/!$/, "", type)
    line = substr(line, RLENGTH + 1)
  } else type = "other"
  k = (type == "feat") ? "Features" : (type == "fix") ? "Bug fixes" : (type == "perf") ? "Improvements" \
    : (type == "docs") ? "Documentation" : (type ~ /^(chore|ci|build|refactor|test|style|revert)$/) ? "Maintenance" : "Other changes"
  add(k, line); next
}
/^\*\*Full Changelog/ { footer = $0 }
END {
  n = split("Features|Bug fixes|Improvements|Documentation|Maintenance|Other changes", order, "|")
  for (i = 1; i <= n; i++) if (bucket[order[i]] != "") printf "### %s\n%s\n", order[i], bucket[order[i]]
  if (footer != "") print footer
}'
