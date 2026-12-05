# routing

Picks the model route from the mod's `route` setting. When the setting names an available route billed as
`included_subscription`, the mod selects it. When no available included route has that name, it throws
`configured_included_route_unavailable`. With no setting, it leaves the choice to the host. It's an example for mod
authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that [chooses a route](../../reference/routes.md#choosing-a-route) or reads [route
fields](../../reference/routes.md#route-fields).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./routing routing
cd routing
pnpm test
```

`mod.test.json` sets `route` to `sol`, sends a `routing` event with `sol` and `astra`, and checks that the mod returns
`{route: 'sol'}`.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/routing` and `omd mods enable
routing`, then grant `model`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains what each grant
allows.

## What to look at

- `api.replace('routing', ...)`, which returns `{route}` or null.
- `api.settings.route` and the check on `available` and `billing`.
