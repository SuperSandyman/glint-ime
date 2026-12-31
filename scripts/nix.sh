#!/usr/bin/env bash
# Enable flakes for this invocation without changing the user's Nix config.
set -euo pipefail
if [[ -z ${NIX_SSL_CERT_FILE:-} && ! -r /etc/ssl/certs/ca-certificates.crt ]]; then
  for cert in /nix/store/*-nss-cacert-*/etc/ssl/certs/ca-bundle.crt; do
    [[ -r $cert ]] || continue
    export NIX_SSL_CERT_FILE="$cert"
    export SSL_CERT_FILE="${SSL_CERT_FILE:-$cert}"
    export CURL_CA_BUNDLE="${CURL_CA_BUNDLE:-$cert}"
    break
  done
fi
exec nix --extra-experimental-features 'nix-command flakes' "$@"
