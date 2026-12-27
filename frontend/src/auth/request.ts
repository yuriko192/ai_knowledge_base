// Each page script is its own bundle, so they reach the one signer and dialog of `app.js` here.

/** Falls back to `fetch` where there is no `app.js`, as in the tests. */
export const apiFetch = (url: string, init?: RequestInit): Promise<Response> => (globalThis.akFetch ?? fetch)(url, init);
