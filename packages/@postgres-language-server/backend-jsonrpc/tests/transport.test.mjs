import { describe, expect, it, mock, spyOn } from "bun:test";

import { Transport } from "../src/transport";

function makeMessage(body) {
  const content = JSON.stringify(body);
  return Buffer.from(
    `Content-Length: ${content.length}\r\nContent-Type: application/vscode-jsonrpc;charset=utf-8\r\n\r\n${content}`,
  );
}

describe("Transport Layer", () => {
  it("should encode requests into the socket", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    const result = transport.request("method", "params");

    expect(socket.write).toHaveBeenCalledWith(
      makeMessage({
        jsonrpc: "2.0",
        id: 0,
        method: "method",
        params: "params",
      }),
    );

    onData(
      makeMessage({
        jsonrpc: "2.0",
        id: 0,
        result: "result",
      }),
    );

    const response = await result;
    expect(response).toBe("result");

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should throw on missing Content-Length headers", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    expect(() => onData(Buffer.from("\r\n"))).toThrowError(
      "incoming message from the remote workspace is missing the Content-Length header",
    );

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should throw on missing colon token", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    expect(() => onData(Buffer.from("Content-Length\r\n"))).toThrowError(
      'could not find colon token in "Content-Length\r\n"',
    );

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should throw on invalid Content-Type", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    expect(() => onData(Buffer.from("Content-Type: text/plain\r\n"))).toThrowError(
      'invalid value for Content-Type expected "application/vscode-jsonrpc", got "text/plain"',
    );

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should throw on unknown request ID", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    expect(() => onData(makeMessage({ jsonrpc: "2.0", id: 0, result: "result" }))).toThrowError(
      "could not find any pending request matching RPC response ID 0",
    );

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should throw on invalid messages", async () => {
    let onData = null;
    const socket = {
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    expect(() => onData(makeMessage({}))).toThrowError(
      'failed to deserialize incoming message from remote workspace, "{}" is not a valid JSON-RPC message body',
    );

    transport.destroy();
    expect(socket.destroy).toHaveBeenCalledOnce();
  });

  it("should reject pending requests when the socket closes", async () => {
    const listeners = {};
    const socket = {
      on(event, fn) {
        listeners[event] = fn;
      },
      write: mock(),
      destroy: mock(),
    };

    const transport = new Transport(socket);

    const pending = transport.request("method", "params");
    listeners.error(new Error("read ECONNRESET"));
    listeners.close(true);

    await expect(pending).rejects.toThrow("read ECONNRESET");
    await expect(transport.request("method", "params")).rejects.toThrow("read ECONNRESET");
  });
});

function frame(id, result) {
  const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", id, result }));
  return Buffer.concat([
    Buffer.from(
      `Content-Length: ${body.length}\r\nContent-Type: application/vscode-jsonrpc;charset=utf-8\r\n\r\n`,
    ),
    body,
  ]);
}

describe("Transport framing", () => {
  function connect() {
    let onData = null;
    const transport = new Transport({
      on(event, fn) {
        if (event === "data") onData = fn;
      },
      write() {},
      destroy() {},
    });
    return { transport, receive: (data) => onData(Buffer.from(data)) };
  }

  // Two messages, so that a chunk can also hold the end of one and the start of the next.
  const results = ["é€😀 first", { text: "😀\r\n\r\n€" }];
  const stream = Buffer.concat(results.map((result, id) => frame(id, result)));

  function request(transport) {
    return Promise.all(results.map(() => transport.request("method", {})));
  }

  it("should read messages split in two at any byte", async () => {
    for (let at = 0; at <= stream.length; at++) {
      const { transport, receive } = connect();
      const responses = request(transport);
      receive(stream.subarray(0, at));
      receive(stream.subarray(at));
      expect(await responses).toEqual(results);
    }
  });

  it("should read messages that arrive byte by byte", async () => {
    const { transport, receive } = connect();
    const responses = request(transport);
    for (const byte of stream) receive([byte]);
    expect(await responses).toEqual(results);
  });

  it("should read several messages in one chunk", async () => {
    const { transport, receive } = connect();
    const responses = request(transport);
    receive(stream);
    expect(await responses).toEqual(results);
  });

  it("should copy a large body once, however many chunks it arrives in", async () => {
    const { transport, receive } = connect();
    const response = transport.request("method", {});
    const result = "é".repeat(500_000);
    const data = frame(0, result);

    let copied = 0;
    const concat = Buffer.concat;
    const spy = spyOn(Buffer, "concat").mockImplementation((chunks, length) => {
      const joined = concat(chunks, length);
      copied += joined.length;
      return joined;
    });
    try {
      for (let at = 0; at < data.length; at += 1000) receive(data.subarray(at, at + 1000));
    } finally {
      spy.mockRestore();
    }

    expect((await response) === result).toBe(true);
    expect(copied).toBeLessThanOrEqual(data.length);
  });

  it.each(["", "abc", "-1", "1.5", "12abc", "268435457", "9".repeat(400)])(
    "should throw on the invalid Content-Length %p",
    (value) => {
      const { receive } = connect();
      expect(() => receive(`Content-Length: ${value}\r\n\r\n`)).toThrowError(
        `invalid value for Content-Length expected at most 268435456 bytes, got "${value}"`,
      );
    },
  );

  it("should throw on a missing Content-Length after other headers", () => {
    const { receive } = connect();
    expect(() => receive("Content-Type: application/vscode-jsonrpc\r\n\r\n")).toThrowError(
      "missing the Content-Length header",
    );
  });

  it("should throw on a header that doesn't end", () => {
    const error = "header of an incoming message from the remote workspace exceeds 8192 bytes";

    const oneLine = connect();
    oneLine.receive("a".repeat(8192));
    expect(() => oneLine.receive("a")).toThrowError(error);

    const manyLines = connect();
    const line = "Content-Length: 1\r\n";
    const fitting = Math.floor(8192 / line.length);
    for (let i = 0; i < fitting; i++) manyLines.receive(line);
    expect(() => manyLines.receive(line)).toThrowError(error);
  });

  it("should read the next message after one it can't match to a request", async () => {
    const { transport, receive } = connect();
    const response = transport.request("method", {});
    expect(() => receive(frame(7, "unknown"))).toThrowError("RPC response ID 7");
    receive(frame(0, "result"));
    expect(await response).toBe("result");
  });
});
