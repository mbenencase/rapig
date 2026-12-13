import http from 'k6/http';
import { Counter } from 'k6/metrics';

const base = __ENV.BASE;
const duration = `${__ENV.DURATION}s`;
const key = __ENV.KEY;
const uploadBody = 'u'.repeat(65536);

const parts = {
    steady: { rate: 1000, users: 300, expected: [200] },
    auth: { rate: 100, users: 50, expected: [200] },
    auth_wrong: { rate: 10, users: 20, expected: [401] },
    upload: { rate: 50, users: 50, expected: [200] },
    download: { rate: 20, users: 50, expected: [200] },
    timeout: { rate: 10, users: 20, expected: [504] },
    gone: { rate: 10, users: 20, expected: [0] },
    limited: { rate: 20, users: 20, expected: [200, 429] },
    flapping: { rate: 50, users: 100, expected: [200, 502, 503, 504] },
    unmatched: { rate: 5, users: 10, expected: [404] },
};

const counters = {};
const scenarios = {};
for (const [name, part] of Object.entries(parts)) {
    for (const status of part.expected) {
        counters[`${name}_${status}`] = new Counter(`answers_${name}_${status}`);
    }
    counters[`${name}_other`] = new Counter(`answers_${name}_other`);
    scenarios[name] = {
        executor: 'constant-arrival-rate',
        exec: name,
        rate: part.rate,
        timeUnit: '1s',
        duration,
        preAllocatedVUs: part.users,
        maxVUs: part.users,
    };
}

export const options = {
    scenarios,
    discardResponseBodies: true,
    insecureSkipTLSVerify: true,
};

function record(name, response) {
    const status = response.status;
    if (parts[name].expected.includes(status)) {
        counters[`${name}_${status}`].add(1);
    } else {
        counters[`${name}_other`].add(1);
        console.warn(`unexpected answer for ${name}: ${status} ${response.error}`);
    }
}

export function steady() {
    record('steady', http.get(`${base}/steady`));
}

export function auth() {
    record('auth', http.get(`${base}/auth`, { headers: { 'x-soak-key': key } }));
}

export function auth_wrong() {
    record('auth_wrong', http.get(`${base}/auth`, { headers: { 'x-soak-key': 'wrong' } }));
}

export function upload() {
    record('upload', http.post(`${base}/upload`, uploadBody));
}

export function download() {
    record('download', http.get(`${base}/download/1048576`));
}

export function timeout() {
    record('timeout', http.get(`${base}/timeout/1000`));
}

export function gone() {
    record('gone', http.get(`${base}/gone/500`, { timeout: '50ms' }));
}

export function limited() {
    record('limited', http.get(`${base}/limited`));
}

export function flapping() {
    record('flapping', http.get(`${base}/flapping`));
}

export function unmatched() {
    record('unmatched', http.get(`${base}/nothing-here`));
}
