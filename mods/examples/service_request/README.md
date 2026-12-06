# example_service_request

Its `probe` tool sends `{text: 'extension-owned request'}` to the `example_echo` service with `sidecars.invoke`, saves
the result in the mod's state and returns it. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that calls a request helper through [sidecars](../../reference/routes.md#sidecars)
([request helper supervision](../../reference/routes.md#request-helper-supervision)).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./service_request service_request
cd service_request
pnpm test
```

`mod.test.json` mocks `sidecars.invoke` and checks that `probe` returns `{ok: true, value}` with the echoed text and
`untrusted: true`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/service_request` and `omd mods
enable example_service_request`, then grant `tools`, `exec` and `store`. [Trust and
permissions](../../../docs/trust-and-permissions.md) explains what each grant allows. It needs a `host.json` service
grant with the id `example_echo`.

## What to look at

- `api.host.tryCall('sidecars.invoke', {id, input})`, which returns `{ok, value}` or `{ok, error}` instead of throwing.
