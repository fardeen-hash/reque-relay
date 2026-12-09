import { describe, expect, it } from "vitest";
import { parseStatus } from "./status";

const OK = 0x12; // bits 1 and 4 only: nothing wrong

describe("parseStatus", () => {
  it("reads a healthy printer as ready", () => expect(parseStatus([OK, OK, OK])).toBe("ready"));
  it("flags paper", () => {
    expect(parseStatus([OK, OK, OK | 0x0c])).toBe("paper_low");
    expect(parseStatus([OK, OK, OK | 0x60])).toBe("paper_out");
    expect(parseStatus([OK, OK | 0x20, OK])).toBe("paper_out");
  });
  it("flags cover open and errors", () => {
    expect(parseStatus([OK | 0x08, OK | 0x04, OK])).toBe("cover_open");
    expect(parseStatus([OK, OK | 0x40, OK])).toBe("error");
    expect(parseStatus([OK | 0x08, OK, OK])).toBe("error");
  });
  it("is unknown when the printer doesn't answer properly", () => {
    expect(parseStatus([])).toBe("unknown");
    expect(parseStatus([OK, OK])).toBe("unknown");
    expect(parseStatus([0x00, OK, OK])).toBe("unknown");
  });
});
