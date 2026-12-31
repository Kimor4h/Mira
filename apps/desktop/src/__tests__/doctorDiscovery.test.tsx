import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { DoctorPage } from "@/pages/DoctorPage";
import type { DiscoveryReportDto } from "@/types/mira";

afterEach(cleanup);

function show(ble: Partial<DiscoveryReportDto>) {
  const discovery: DiscoveryReportDto = {
    devices: [], interfaces: 1, local: 0, unresolved: 0,
    mdns_ipv4: 1, mdns_ipv6: 0, invalid: 0, missing_endpoint: 0, hint: "",
    ...ble,
  };
  render(
    <DoctorPage report={{ discovery, checks: [] }} running={false}
      error={null} lastRunAt={null} onRun={() => {}} />,
  );
}

it("keeps BLE observations separate from usable devices", () => {
  show({ ble_available: true, ble_observed: 3, ble_endpoints: 1 });
  expect(screen.getByText("可用")).toBeTruthy();
  for (const [label, count] of [["BLE 观测设备", "3"], ["BLE 同网端点", "1"], ["发现设备", "0"]]) {
    const metric = screen.getByText(label).parentElement!;
    expect(within(metric).getByLabelText(count)).toBeTruthy();
  }
});

it("renders older reports without BLE fields", () => {
  show({});
  expect(screen.getByText("不可用")).toBeTruthy();
  expect(screen.getByText("mDNS IPv4")).toBeTruthy();
});

it("flags adapters without BLE 5.0 extended advertising", () => {
  show({ ble_available: true, ble_extended: false, ble_scan_mode: "legacy", ble_observed: 0, ble_endpoints: 0 });
  expect(screen.getByText("仅传统 BLE")).toBeTruthy();
});

it("distinguishes runtime legacy fallback from hardware limitation", () => {
  show({ ble_available: true, ble_extended: true, ble_scan_mode: "legacy", ble_observed: 1, ble_endpoints: 0 });
  expect(screen.getByText("传统扫描（已回退）")).toBeTruthy();
  expect(screen.queryByText("仅传统 BLE")).toBeNull();
});

it("distinguishes unknown hardware capability in legacy fallback mode", () => {
  show({ ble_available: true, ble_extended: null, ble_scan_mode: "legacy", ble_observed: 0, ble_endpoints: 0 });
  expect(screen.getByText("传统扫描（已回退）")).toBeTruthy();
  expect(screen.queryByText("仅传统 BLE")).toBeNull();
});
