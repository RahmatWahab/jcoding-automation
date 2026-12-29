#!/usr/bin/env bash
set -Eeuo pipefail

image_id="$(docker image ls --filter 'reference=agentic-mat-validation:*' --format '{{.ID}}' | head -1)"
test -n "$image_id"

inspection="$(docker image inspect "$image_id")"
printf '%s\n' "$inspection" >"${AGENTIC_MAT_EVIDENCE_DIR}/tests/image-inspection.json"

test "$(docker image inspect --format '{{.Config.User}}' "$image_id")" = "app"
test "$(docker run --rm "$image_id")" = "validation-smoke-ok"
