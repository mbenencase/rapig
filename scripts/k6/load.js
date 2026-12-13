import http from 'k6/http';
import { check } from 'k6';
import exec from 'k6/execution';

const url = __ENV.URL;
const method = __ENV.METHOD || 'GET';
const bodyBytes = parseInt(__ENV.BODY_BYTES || '0', 10);
const body = bodyBytes > 0 ? 'u'.repeat(bodyBytes) : null;
const headers = {};
if (__ENV.HEADER_NAME) {
    headers[__ENV.HEADER_NAME] = __ENV.HEADER_VALUE;
}
const warmupMs = parseInt(__ENV.WARMUP, 10) * 1000;
const duration = `${parseInt(__ENV.WARMUP, 10) + parseInt(__ENV.DURATION, 10)}s`;
const scenario = __ENV.MODE === 'open'
    ? {
        executor: 'constant-arrival-rate',
        rate: parseInt(__ENV.RATE, 10),
        timeUnit: '1s',
        duration,
        preAllocatedVUs: parseInt(__ENV.OPEN_USERS, 10),
        maxVUs: parseInt(__ENV.OPEN_USERS, 10),
    }
    : {
        executor: 'constant-vus',
        vus: parseInt(__ENV.USERS, 10),
        duration,
    };

export const options = {
    scenarios: { load: scenario },
    discardResponseBodies: true,
    insecureSkipTLSVerify: true,
    thresholds: {
        'http_reqs{phase:measured}': ['count>=0'],
        'http_req_duration{phase:measured}': ['max>=0'],
    },
};

export default function () {
    const phase = exec.instance.currentTestRunDuration >= warmupMs ? 'measured' : 'warmup';
    const response = http.request(method, url, body, { headers, tags: { phase } });
    check(response, { 'status is 200': (r) => r.status === 200 });
}
