#!/bin/sh
# Upload a release tree to the Cloudflare R2 bucket (S3 API) with a token
# scoped to that one bucket. Requires: aws CLI, R2_ACCOUNT_ID, R2_BUCKET,
# AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY (the R2 token).
#   release/upload-r2.sh <dir>     (dir mirrors the bucket layout: channels/, guest/, app/)
set -eu
dir=${1:?release dir}
: "${R2_ACCOUNT_ID:?}" "${R2_BUCKET:?}"
endpoint="https://${R2_ACCOUNT_ID}.r2.cloudflarestorage.com"
# R2 takes region "auto"; the aws CLI refuses to run without a region. Newer
# CLIs also send checksum headers R2 may reject; Cloudflare recommends sending
# them only when required.
export AWS_DEFAULT_REGION=${AWS_DEFAULT_REGION:-auto}
export AWS_REQUEST_CHECKSUM_CALCULATION=when_required
export AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
command -v aws >/dev/null || { echo "upload-r2.sh: aws CLI not found" >&2; exit 1; }
# Artifacts first, manifests last, so a manifest never points at a missing file.
aws s3 sync "$dir" "s3://$R2_BUCKET/" --endpoint-url "$endpoint" --exclude 'channels/*' --exclude 'install.sh*'
aws s3 sync "$dir" "s3://$R2_BUCKET/" --endpoint-url "$endpoint" --exclude '*' --include 'channels/*' --include 'install.sh*' \
	--cache-control 'no-cache'
