import { check, sleep } from 'k6';
import exec from 'k6/execution';
import http from 'k6/http';
import { baseUrl, jsonBody, requestParams } from './config.js';

export { options } from './config.js';

const productsUrl = `${baseUrl(8086)}/products`;
const jsonHeaders = { 'Content-Type': 'application/json' };
const conflictExpected = http.expectedStatuses(409);
const notFoundExpected = http.expectedStatuses(404);

function matches(res, product) {
  const body = jsonBody(res);
  return body?.id === product.id && body.name === product.name && body.priceCents === product.priceCents;
}

export function setup() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export default function (runId) {
  const product = { id: `k6-${runId}-${exec.scenario.iterationInTest}`, name: 'Load test pen', priceCents: 299 };
  const productUrl = `${productsUrl}/${product.id}`;
  const write = (name, extra = {}) => ({ ...requestParams(name), headers: jsonHeaders, ...extra });

  const created = http.post(productsUrl, JSON.stringify(product), write('POST /products'));
  if (!check(created, {
    'create returns 201': (res) => res.status === 201,
    'create returns the product': (res) => matches(res, product),
  })) {
    sleep(0.2);
    return;
  }

  const duplicate = http.post(productsUrl, JSON.stringify(product),
    write('POST /products (duplicate)', { responseCallback: conflictExpected }));
  check(duplicate, { 'duplicate create returns 409': (res) => res.status === 409 });

  const loaded = http.get(productUrl, requestParams('GET /products/:id'));
  check(loaded, {
    'read returns 200': (res) => res.status === 200,
    'read matches the create': (res) => matches(res, product),
  });

  const updated = { ...product, name: 'Load test pen (updated)', priceCents: 349 };
  const replaced = http.put(productUrl, JSON.stringify({ name: updated.name, priceCents: updated.priceCents }),
    write('PUT /products/:id'));
  check(replaced, {
    'update returns 200': (res) => res.status === 200,
    'update returns the new fields': (res) => matches(res, updated),
  });

  const reloaded = http.get(productUrl, requestParams('GET /products/:id'));
  check(reloaded, { 'read sees the update': (res) => res.status === 200 && matches(res, updated) });

  const deleted = http.del(productUrl, null, requestParams('DELETE /products/:id'));
  check(deleted, { 'delete returns 204': (res) => res.status === 204 });

  const missing = http.get(productUrl, { ...requestParams('GET /products/:id (deleted)'), responseCallback: notFoundExpected });
  check(missing, { 'deleted product returns 404': (res) => res.status === 404 });

  sleep(0.2);
}