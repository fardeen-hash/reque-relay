import { describe, it, expect } from "vitest";
import { getLocalSubnets, probePort } from "./scanner";

describe("Local Relay Subnet Scanner", () => {
  it("detects local subnets or provides a safe fallback", () => {
    const subnets = getLocalSubnets();
    expect(Array.isArray(subnets)).toBe(true);
    expect(subnets.length).toBeGreaterThan(0);
    // Each subnet should match standard IPv4 prefix format (e.g. 192.168.1)
    expect(subnets[0]).toMatch(/^\d{1,3}\.\d{1,3}\.\d{1,3}$/);
  });

  it("probes an unused IP address and returns open: false within timeout", async () => {
    // 192.0.2.1 is reserved documentation range (TEST-NET-1), guaranteed unreachable
    const res = await probePort("192.0.2.1", 9100, 150);
    expect(res.open).toBe(false);
    expect(res.responseTimeMs).toBeGreaterThanOrEqual(0);
  });
});
