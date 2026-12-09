// Tiny socket.io v4 server with the relay part of requeue-mvp/server/socket.ts, to check the Rust client talks to a real socket.io server.
// Usage: node tools/mock-socket-server.cjs <path to requeue-mvp>   (uses its node_modules/socket.io)
const path = require("path");
const root = process.argv[2];
if (!root) throw new Error("pass the path to requeue-mvp");
const { Server } = require(require.resolve("socket.io", { paths: [root] }));
const http = require("http");
const srv = http.createServer();
const io = new Server(srv, { cors: { origin: "*" } });
const TOKEN = "test-relay-token";
io.use((s, next) => {
  const a = s.handshake.auth || {};
  if (a.token === "revoked") return next(new Error("Unauthorized: this relay was signed out"));
  if (a.token !== TOKEN || !a.relayBranchId) return next(new Error("Invalid authentication token"));
  s.data.branchId = a.relayBranchId;
  next();
});
io.on("connection", (s) => {
  console.log("connected", s.data.branchId);
  s.on("join-relay", (d) => {
    console.log("join-relay", JSON.stringify(d));
    s.emit("printer-health-request", [{ stationId: "st1", connectionType: "usb_driver", targetAddress: "X", port: null }]);
    s.emit("print-kot-job", [{ jobId: "j1", orderId: "o1234567890", branchId: d.branchId, stationId: "st1", stationName: "Kitchen", connectionType: "network_ip", targetAddress: "127.0.0.1", port: 1, escposBase64: "AA==", createdAt: "" }]);
  });
  for (const ev of ["print-job-ack", "printer-status", "scan-printers-response", "printer-moved"]) s.on(ev, (d) => console.log(ev, JSON.stringify(d)));
  s.on("relay-sign-out", () => { console.log("relay-sign-out"); s.disconnect(true); });
});
srv.listen(Number(process.env.PORT || 3999), () => console.log("mock socket.io on", srv.address().port));
