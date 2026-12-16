function positiveInteger(name, fallback) {
  const value = Number(__ENV[name] ?? fallback);
  if (!Number.isSafeInteger(value) || value < 1) {
    throw new Error(`${name} must be a positive integer`);
  }
  return value;
}

export const options = {
  vus: positiveInteger('LOAD_VUS', 5),
  duration: __ENV.LOAD_DURATION ?? '30s',
  thresholds: {
    checks: ['rate==1'],
    iterations: ['count>0'],
    http_req_failed: ['rate<0.01'],
    http_req_duration: [`p(95)<${positiveInteger('LOAD_P95_MS', 500)}`],
  },
};

export function baseUrl(port) {
  return (__ENV.BASE_URL || `http://127.0.0.1:${port}`).replace(/\/+$/, '');
}

export function requestParams(name) {
  return { timeout: '5s', tags: { name } };
}

export function jsonBody(response) {
  try {
    return JSON.parse(response.body);
  } catch (error) {
    if (!(error instanceof SyntaxError)) throw error;
    return null;
  }
}
