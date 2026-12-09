import { describe, it, expect } from "vitest";
import * as path from "path";
import { normalizeAddress, normalizeCode, pairingFilePath } from "./setup";

describe("relay setup", () => {
  it("puts the pairing file next to the exe when packaged, else next to the source", () => {
    const exe = path.join("C:", "Shop", "ReQuePrint.exe");
    expect(pairingFilePath(true, exe, "/src/relay")).toBe(path.join("C:", "Shop", ".relay-pairing.json"));
    expect(pairingFilePath(false, exe, "/src/relay")).toBe(path.join("/src/relay", ".relay-pairing.json"));
  });

  it("normalizes the ReQue address", () => {
    expect(normalizeAddress("app.example.com")).toBe("https://app.example.com");
    expect(normalizeAddress(" https://app.example.com/#/admin ")).toBe("https://app.example.com");
    expect(normalizeAddress("http://localhost:3000/")).toBe("http://localhost:3000");
    expect(normalizeAddress("")).toBeNull();
    expect(normalizeAddress("hello")).toBeNull();
    expect(normalizeAddress("http://")).toBeNull();
  });

  it("accepts only 6-digit codes", () => {
    expect(normalizeCode("123 456")).toBe("123456");
    expect(normalizeCode("123-456")).toBe("123456");
    expect(normalizeCode("12345")).toBeNull();
    expect(normalizeCode("12345a")).toBeNull();
  });
});
