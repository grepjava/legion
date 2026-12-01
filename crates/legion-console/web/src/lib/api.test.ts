// The API client's retries, checked without a browser or a cluster:
// `npm test`.
import { describe, expect, it } from 'vitest';
import { sendRetrying } from './api.ts';

const answer = new Response('{}', { status: 200 });

/** A send failing without an answer `fails` times, then answering. */
function flaky(fails: number) {
  let tries = 0;
  const send = async () => {
    tries++;
    if (tries <= fails) throw new TypeError('Failed to fetch');
    return answer;
  };
  return { send, tries: () => tries };
}

const waited: number[] = [];
const sleep = async (ms: number) => {
  waited.push(ms);
};

describe('sendRetrying', () => {
  it('asks a read again after a dropped request, waiting between', async () => {
    waited.length = 0;
    const f = flaky(2);
    expect(await sendRetrying(f.send, true, [500, 1000], sleep)).toBe(answer);
    expect(f.tries()).toBe(3);
    expect(waited).toEqual([500, 1000]);
  });

  it('gives up on a read after its last wait, with the error', async () => {
    const f = flaky(5);
    await expect(sendRetrying(f.send, true, [500, 1000], sleep)).rejects.toThrow('Failed to fetch');
    expect(f.tries()).toBe(3);
  });

  it('sends a change once: it may have gone through', async () => {
    const f = flaky(1);
    await expect(sendRetrying(f.send, false, [500, 1000], sleep)).rejects.toThrow('Failed to fetch');
    expect(f.tries()).toBe(1);
  });

  it('does not ask again once answered, whatever the status', async () => {
    let tries = 0;
    const refused = new Response('{}', { status: 503 });
    const send = async () => {
      tries++;
      return refused;
    };
    expect(await sendRetrying(send, true, [500, 1000], sleep)).toBe(refused);
    expect(tries).toBe(1);
  });
});
