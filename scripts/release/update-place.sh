#!/bin/bash
# Serves FOLDER at https://localhost:8443, with a certificate that this computer then trusts.
# Only for a computer that is thrown away afterwards (GitHub's): it adds a root certificate.
# Usage: update-place.sh FOLDER
set -euo pipefail
[ "${GITHUB_ACTIONS:-}" = true ] || { echo "only on GitHub's computers" >&2; exit 1; }
mkdir -p "$1"; keys=$(mktemp -d); cd "$keys"
cat > ca.cnf <<'C'
[req]
distinguished_name=n
x509_extensions=e
prompt=no
[n]
CN=NDM update test
[e]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
subjectKeyIdentifier=hash
C
printf '[req]\ndistinguished_name=n\nprompt=no\n[n]\nCN=localhost\n' > leaf.cnf
printf 'basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\nkeyUsage=digitalSignature,keyEncipherment\n' > leaf.ext
openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 30 -config ca.cnf -keyout ca.key -out ca.pem 2>/dev/null
openssl req -newkey rsa:2048 -sha256 -nodes -config leaf.cnf -keyout leaf.key -out leaf.csr 2>/dev/null
openssl x509 -req -sha256 -days 30 -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -extfile leaf.ext -out leaf.pem 2>/dev/null
rm ca.key
if [ "$RUNNER_OS" = macOS ]; then
  sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain ca.pem
else
  certutil -addstore -f Root ca.pem
fi
cat > serve.py <<'P'
import functools, http.server, ssl, sys
h = functools.partial(http.server.SimpleHTTPRequestHandler, directory=sys.argv[1])
s = http.server.ThreadingHTTPServer(("localhost", 8443), h)
c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain("leaf.pem", "leaf.key")
s.socket = c.wrap_socket(s.socket, server_side=True); s.serve_forever()
P
py=python; [ "$RUNNER_OS" = Windows ] || py=python3
nohup $py serve.py "$1" > serve.log 2>&1 < /dev/null &
sleep 3; curl -sS --cacert ca.pem ${COMSPEC:+--ssl-no-revoke} -o /dev/null -w 'the place for updates answers %{http_code}\n' https://localhost:8443/
