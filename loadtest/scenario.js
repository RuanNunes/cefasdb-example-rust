import { check, sleep } from 'k6';
import exec from 'k6/execution';
import http from 'k6/http';
import { baseUrl, jsonBody, requestParams } from './config.js';

export { options } from './config.js';

const webhooksUrl = `${baseUrl(8086)}/webhooks`;
const headers = { 'Content-Type': 'application/json' };
const duplicateStatus = http.expectedStatuses(409);

export function setup() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export default function (runId) {
  const receipt = {
    id: `k6-${runId}-${exec.scenario.iterationInTest}`,
    type: 'payment.received',
  };
  const payload = JSON.stringify(receipt);
  const accepted = http.post(webhooksUrl, payload, { ...requestParams('POST /webhooks (new)'), headers });
  if (check(accepted, {
    'first delivery accepted (201)': (res) => res.status === 201,
    'receipt matches the delivery': (res) => {
      const body = jsonBody(res);
      return body?.id === receipt.id && body.type === receipt.type;
    },
  })) {
    const duplicate = http.post(webhooksUrl, payload, {
      ...requestParams('POST /webhooks (duplicate)'),
      headers,
      responseCallback: duplicateStatus,
    });
    check(duplicate, { 'repeat delivery rejected (409)': (res) => res.status === 409 });
  }
  sleep(0.2);
}
