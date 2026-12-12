#!/bin/bash
# Only the signing step receives Environment secrets. Never run Gradle here.
set -euo pipefail
[[ "$GITHUB_REF" == refs/heads/main && "$GITHUB_EVENT_NAME" == workflow_dispatch ]]
: "${ANDROID_QA_PASSWORD:?}" "${ANDROID_QA_P12_BASE64:?}"
(( $# > 0 ))
umask 077
key=$(mktemp "$RUNNER_TEMP/qa.XXXXXXXX")
trap 'rm -f "$key"' EXIT
printf '%s' "$ANDROID_QA_P12_BASE64" | base64 --decode > "$key"
unset ANDROID_QA_P12_BASE64
signer="$ANDROID_HOME/build-tools/35.0.0/apksigner"
for apk in "$@"; do
  "$signer" sign --ks "$key" --ks-type PKCS12 --ks-key-alias droidbridge-qa \
    --ks-pass env:ANDROID_QA_PASSWORD --key-pass env:ANDROID_QA_PASSWORD \
    --v4-signing-enabled false "$apk"
  digest=$("$signer" verify --print-certs "$apk" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p')
  [[ "$digest" == f58a71d6727c55a7910cb54903bf6332a23b77bc2de341691c0745914f1b4148 ]]
  echo "QA certificate SHA256: $digest"
done
