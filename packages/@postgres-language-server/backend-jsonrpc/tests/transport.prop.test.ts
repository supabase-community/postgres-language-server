import { expect } from "bun:test";

import { gen, property } from "@anomaly/tear/pbt";
import { propTest } from "@anomaly/tear/pbt/bun";

import { Transport } from "../src/transport";

// Multi-byte characters, so that a chunk can end inside one, and the bytes of the framing.
const text = gen.stringOf(gen.constantFrom("a", "é", "€", "😀", "\r", "\n", ":"), { maxLength: 6 });
const value = gen.oneOf(
  text,
  gen.int({ min: -3, max: 3 }),
  gen.bool(),
  gen.constant(null),
  gen.record({ text, list: gen.array(text, { maxLength: 2 }) }),
);

const response = gen.record({
  value,
  isError: gen.bool(),
  // Responses are sent in the order of these keys, not of the requests.
  order: gen.int({ min: 0, max: 5 }),
  // Server notifications sent before the response, which the transport ignores.
  notificationsBefore: gen.int({ min: 0, max: 1 }),
  withContentType: gen.bool(),
});

const input = gen.record({
  responses: gen.array(response, { minLength: 1, maxLength: 4 }),
  // Sizes of the chunks the stream is cut into, repeated until the stream ends.
  chunkSizes: gen.array(gen.int({ min: 1, max: 9 }), { minLength: 1, maxLength: 8 }),
});

function frame(message: unknown, withContentType: boolean): Buffer {
  const body = Buffer.from(JSON.stringify(message));
  const contentType = withContentType
    ? "Content-Type: application/vscode-jsonrpc;charset=utf-8\r\n"
    : "";
  return Buffer.concat([Buffer.from(`Content-Length: ${body.length}\r\n${contentType}\r\n`), body]);
}

propTest(
  "any split of a stream of framed responses settles every request with its own response",
  property(input, async ({ responses, chunkSizes }, cx) => {
    let onData: ((data: Buffer) => void) | null = null;
    const transport = new Transport({
      on(event: string, fn: (data: Buffer) => void) {
        if (event === "data") onData = fn;
      },
      write() {},
      destroy() {},
    });

    const settled: { id: number; outcome: "result" | "error"; value: unknown }[] = [];
    responses.forEach((_, id) => {
      transport.request("method", { id }).then(
        (value) => settled.push({ id, outcome: "result", value }),
        (value) => settled.push({ id, outcome: "error", value }),
      );
    });

    const order = responses.map((r, id) => ({ ...r, id })).toSorted((a, b) => a.order - b.order);
    const stream = Buffer.concat(
      order.flatMap((r) => [
        ...Array.from({ length: r.notificationsBefore }, () =>
          frame({ jsonrpc: "2.0", method: "notification", params: r.value }, r.withContentType),
        ),
        frame(
          r.isError
            ? { jsonrpc: "2.0", id: r.id, error: r.value }
            : { jsonrpc: "2.0", id: r.id, result: r.value },
          r.withContentType,
        ),
      ]),
    );

    let offset = 0;
    for (let i = 0; offset < stream.length; i++) {
      const size = chunkSizes[i % chunkSizes.length];
      onData!(stream.subarray(offset, offset + size));
      offset += size;
    }
    cx.collect(stream.toString("utf-8").length < stream.length ? "multi-byte" : "ascii");

    await Promise.resolve();
    expect(settled.toSorted((a, b) => a.id - b.id)).toEqual(
      responses.map((r, id) => ({ id, outcome: r.isError ? "error" : "result", value: r.value })),
    );
  }),
);
