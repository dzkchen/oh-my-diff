# kernel

Changes model requests and responses with interceptors. It sends each model request to the `astra` route when that route
is available and billed as `included_subscription`, and it replaces `experimental` with `preview` in streamed text. It
also registers an empty `tool_result` middleware. It's an example for mod authors. OMD+ and OMD Core don't install it.

Read it if you're building a mod that uses [interceptors](../../reference/interceptors.md#apiintercept), changes the
[route of a model request](../../reference/model-requests.md#model_request-route-and-effort) or rewrites [response
stream chunks](../../reference/model-requests.md#response_stream-chunks).

## Try it

Copy it into a new project and run its offline tests:

```sh
omd-mod-author example ./kernel kernel
cd kernel
pnpm test
```

`mod.test.json` sends a `model_request` from route `sol` with `sol` and `astra` available, then checks that the core
receives the request on `astra` and that the trace records the `kernel` interceptor.

To load it into OMD from a checkout of this repository, run `omd install ./mods/examples/kernel` and `omd mods enable
kernel`, then grant `middleware`. [Trust and permissions](../../../docs/trust-and-permissions.md) explains what each
grant allows. Its manifest sets `hook_budget_ms` to 250.

## What to look at

- `api.intercept('model_request', ...)`, which passes a changed `route` to `next`.
- `api.intercept('response_stream', {match: {kind: 'text'}}, ...)`, which edits text chunks.
- `api.middleware('tool_result', ...)`.
