#!/bin/sh
# Installs a release on this host and switches to it (D128), as root:
#
#   install.sh v0.1.0
#
# The release goes to /opt/sona/releases/<tag>, /opt/sona/current points at it. The
# agent image is built here from the release's Dockerfile and tagged twice: with the
# version and as `current`, which control-plane.toml names. Going back is installing
# the older tag again; it is already on disk and is not fetched twice.
set -eu

repo=ideeockus/sona-acp
root=/opt/sona
tag=${1:?usage: install.sh <tag>}
name="sona-plane-$tag-x86_64-linux"
dir="$root/releases/$tag"

if [ ! -d "$dir" ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  url="https://github.com/$repo/releases/download/$tag/$name.tar.gz"
  curl --fail --silent --show-error --location -o "$tmp/$name.tar.gz" "$url"
  curl --fail --silent --show-error --location -o "$tmp/$name.tar.gz.sha256" "$url.sha256"
  (cd "$tmp" && sha256sum --check --quiet "$name.tar.gz.sha256")
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  mkdir -p "$root/releases"
  mv "$tmp/$name" "$dir"
fi

docker build --quiet -t "sona-plane-agent:$tag" "$dir/images/agent"
docker tag "sona-plane-agent:$tag" sona-plane-agent:current

# RustFS and SearXNG at the versions this release pins.
docker compose -p sona --env-file /etc/sona/env -f "$dir/deploy/compose.yaml" up -d

ln -sfn "releases/$tag" "$root/current.next"
mv -T "$root/current.next" "$root/current"
systemctl restart control-plane
echo "control plane $tag"
