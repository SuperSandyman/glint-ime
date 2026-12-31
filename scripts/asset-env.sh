# Optional local assets for tests. Never download models or modify the source tree.
asset_root="${GLINT_MITSUME_ASSET_ROOT:-$repo_root/artifacts/assets}"
if [[ -z ${GLINT_MITSUME_LIB:-} && -f "$asset_root/lib/libmitsume_ggml.so" ]]; then
  export GLINT_MITSUME_LIB="$asset_root/lib/libmitsume_ggml.so"
fi
if [[ -z ${GLINT_MITSUME_MODEL:-} && -d "$asset_root/models/mitsume-v1-nano" ]]; then
  export GLINT_MITSUME_MODEL="$asset_root/models/mitsume-v1-nano"
fi
unset asset_root
