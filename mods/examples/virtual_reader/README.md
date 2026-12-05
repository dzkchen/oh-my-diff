# example_virtual_reader

Serves one read-only resource, `fixture://manual/intro`, through a virtual read on the `fixture` scheme. Any other URI
or a cursor fails with `resource_unavailable`. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that answers virtual reads
([`api.virtualRead`](../../reference/sdk-helpers.md#other-api-members)).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./virtual_reader virtual_reader
cd virtual_reader
pnpm test
```

`mod.test.json` reads `fixture://manual/intro` and checks the returned page: URI, URL, identity, revision, text, anchors
and no cursor.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/virtual_reader` and `omd mods
enable example_virtual_reader`, then grant `virtual_reads`. [Trust and
permissions](../../../docs/trust-and-permissions.md) explains what each grant allows.

## What to look at

- `api.virtualRead({scheme, version}, handler)`.
- The page fields the handler returns: `canonical_uri`, `canonical_url`, `identity`, `revision`, `text`, `anchors`,
  `cursor` and `truncated`, and the check against `request.max_bytes`.
