# GPT pet animation assets

The `.petpack` files in this directory are generated from the `pets/gpt`
animation pack by [hunmer/aboutme-pets](https://github.com/hunmer/aboutme-pets):

- Source: <https://github.com/hunmer/aboutme-pets/tree/main/pets/gpt>
- Upstream author: hunmer
- Base character art: [lokicorvus/crosspet](https://github.com/lokicorvus/crosspet)
- Licence: [CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/)

The animations are **not** covered by this repository's MIT licence. They may
not be used commercially, and redistributed derivatives must keep the same
licence and attribution. See the upstream README for details.

The generated packs are intentionally not committed to git. They are published
to the Forgejo generic package registry as `shylock/pet-gpt-animations/gpt-2`
and fetched by `pet-render/build.rs`. To recreate them from upstream, run:

```sh
python3 scripts/import_gpt_animations.py
```

To publish regenerated packs:

```sh
FORGE_TOKEN=... FORGEJO_LINK_REPO=shylock/pet \
  python3 scripts/upload_gpt_animations.py
```
