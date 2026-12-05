#!/bin/bash
# Create a self-signed "Course Share Local" code-signing identity in the login
# keychain. Signing every local build with it keeps the app's identity stable,
# so macOS remembers privacy permissions (Downloads folder) across rebuilds
# instead of asking again after every install.
set -euo pipefail

NAME="Course Share Local"
if security find-identity -p codesigning | grep -qF "$NAME"; then
    echo "已存在签名证书：$NAME"
    exit 0
fi

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cat > "$WORK/cert.cnf" <<'EOF'
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = Course Share Local
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF

openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$WORK/key.pem" -out "$WORK/cert.pem" -config "$WORK/cert.cnf" 2>/dev/null
openssl pkcs12 -export -legacy -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
    -out "$WORK/id.p12" -passout pass:course-share -name "$NAME" 2>/dev/null \
  || openssl pkcs12 -export -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
    -out "$WORK/id.p12" -passout pass:course-share -name "$NAME"
security import "$WORK/id.p12" -k "$HOME/Library/Keychains/login.keychain-db" \
    -P course-share -T /usr/bin/codesign
echo "完成。现有签名身份："
security find-identity -p codesigning | grep -F "$NAME" || true
