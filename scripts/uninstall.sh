#!/usr/bin/env bash
# Remove Glint IME artifacts installed under a prefix. Does not touch the default
# IME, ~/.config/fcitx5, Mozc, /etc, or running processes. User data is removed
# only with explicit --purge-data.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
repo_root=$PWD

prefix=""
isolated_root=""
purge_data=0
while (($#)); do
  case "$1" in
    --prefix) prefix=${2:?}; shift 2 ;;
    --isolated-root) isolated_root=${2:?}; shift 2 ;;
    --purge-data) purge_data=1; shift ;;
    -h|--help)
      echo "usage: scripts/uninstall.sh [--prefix DIR | --isolated-root DIR] [--purge-data]" >&2
      exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

if [[ -n $isolated_root && -n $prefix ]]; then
  echo "use either --prefix or --isolated-root, not both" >&2
  exit 2
fi
if [[ -n $isolated_root ]]; then
  isolated_root=$(readlink -m -- "$isolated_root")
  prefix="$isolated_root/prefix"
elif [[ -n $prefix ]]; then
  prefix=$(readlink -m -- "$prefix")
else
  isolated_root="$repo_root/artifacts/install-root"
  prefix="$isolated_root/prefix"
fi
if [[ -z $prefix || $prefix == "/" || $prefix == "$HOME" ]]; then
  echo "refusing unsafe uninstall prefix: '$prefix'" >&2
  exit 2
fi

removed=0
remove_path() {
  local path=$1
  if [[ -e $path || -L $path ]]; then
    rm -rf -- "$path"
    echo "removed=$path"
    removed=1
  fi
}
remove_path "$prefix/bin/glint"
remove_path "$prefix/bin/glint-dict"
remove_path "$prefix/bin/glint-settings"
remove_path "$prefix/share/applications/glint-settings.desktop"
remove_path "$prefix/lib/fcitx5/glint-ime.so"
remove_path "$prefix/lib/fcitx5/libglint_ffi.so"
remove_path "$prefix/share/fcitx5/addon/glint-ime.conf"
remove_path "$prefix/share/fcitx5/inputmethod/glint-ime.conf"
remove_path "$prefix/share/doc/glint-ime"
remove_path "$prefix/share/glint-ime"
if [[ -n $isolated_root ]]; then
  remove_path "$isolated_root/env.sh"
fi

if (( purge_data )); then
  if [[ -n $isolated_root ]]; then
    remove_path "$isolated_root/data/glint-ime"
  else
    if [[ -z ${XDG_DATA_HOME:-} ]]; then
      echo "--purge-data without --isolated-root requires XDG_DATA_HOME to be set explicitly" >&2
      exit 2
    fi
    remove_path "$XDG_DATA_HOME/glint-ime"
  fi
fi

# Drop empty directories inside the prefix, never the prefix parent itself.
for dir in   "$prefix/bin" "$prefix/lib/fcitx5" "$prefix/lib"   "$prefix/share/fcitx5/addon" "$prefix/share/fcitx5/inputmethod"   "$prefix/share/fcitx5" "$prefix/share/doc/glint-ime" "$prefix/share/doc"   "$prefix/share/glint-ime" "$prefix/share"; do
  rmdir --ignore-fail-on-non-empty -- "$dir" 2>/dev/null || true
done
rmdir --ignore-fail-on-non-empty -- "$prefix" 2>/dev/null || true

echo "uninstalled_prefix=$prefix"
echo "default_ime_modified=no"
if (( ! removed )); then
  echo "nothing_to_remove"
fi
