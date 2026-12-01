#!/bin/bash
# Managed by Ansible (roles/forge_cache).
# Makes the forge cache's CA in DIR/ca and its server certificate in
# DIR/private, and makes them again when their names change or they
# have less than 30 days left. Prints CHANGED when it made either.
# Usage: forge-cache-certs.sh DIR OWNER SUBJECT_ALT_NAMES NAME_CONSTRAINTS
set -euo pipefail
dir=$1 owner=$2 sans=$3 constraints=$4
days=3650
renew=$((30 * 24 * 3600))
umask 077
install -d -m 0700 "$dir/ca"

valid() {
  [ -s "$1" ] && openssl x509 -in "$1" -noout -checkend "$renew" > /dev/null &&
    [ "$(cat "$2" 2>/dev/null)" = "$3" ]
}

changed=
if ! valid "$dir/ca/ca.crt" "$dir/ca/names" "$constraints"; then
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days "$days" \
    -keyout "$dir/ca/ca.key" -out "$dir/ca/ca.crt" \
    -subj "/CN=Janitor forge cache CA $(hostname)" \
    -addext "basicConstraints=critical,CA:TRUE,pathlen:0" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -addext "nameConstraints=critical,$constraints" 2> /dev/null
  chmod 0644 "$dir/ca/ca.crt"
  printf '%s\n' "$constraints" > "$dir/ca/names"
  changed=1
fi

if [ -n "$changed" ] || ! valid "$dir/private/server.crt" "$dir/private/names" "$sans"; then
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$dir/private/server.key" -out "$dir/private/server.csr" \
    -subj "/CN=Janitor forge cache" 2> /dev/null
  openssl x509 -req -in "$dir/private/server.csr" -days "$days" \
    -CA "$dir/ca/ca.crt" -CAkey "$dir/ca/ca.key" -CAcreateserial -CAserial "$dir/ca/serial" \
    -out "$dir/private/server.crt" -extfile <(printf '%s\n' \
      "basicConstraints=critical,CA:FALSE" \
      "keyUsage=critical,digitalSignature" \
      "extendedKeyUsage=serverAuth" \
      "subjectAltName=$sans") 2> /dev/null
  openssl verify -CAfile "$dir/ca/ca.crt" "$dir/private/server.crt" > /dev/null
  cat "$dir/private/server.crt" "$dir/ca/ca.crt" > "$dir/private/server-chain.crt"
  printf '%s\n' "$sans" > "$dir/private/names"
  rm -f "$dir/private/server.csr"
  chown "$owner" "$dir/private/server.key" "$dir/private/server.crt" \
    "$dir/private/server-chain.crt" "$dir/private/names"
  changed=1
fi

if [ -n "$changed" ]; then
  echo CHANGED
fi
