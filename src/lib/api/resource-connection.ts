import { invoke } from "@tauri-apps/api/core";
import type {
  ResourceCapabilities,
  ResourceConnection,
  ResourceConnectionCapabilityRequest,
  ResourceConnectionInput,
  ResourceConnectionListOptions,
  ResourceConnectionPage,
  ResourceConnectionProbeResult,
  ResourceConnectionTestRequest,
} from "@/types";

export const resourceConnectionApi = {
  list: ({ limit, cursor }: ResourceConnectionListOptions = {}) =>
    invoke<ResourceConnectionPage>("list_resource_connections", { limit, cursor }),
  test: (request: ResourceConnectionTestRequest) =>
    invoke<ResourceConnectionProbeResult>("test_resource_connection", { request }),
  /** 每次保存操作生成一个 UUID。响应丢失时，用同一个 requestId 重试。 */
  save: (input: ResourceConnectionInput, requestId?: string) =>
    invoke<ResourceConnection>("save_resource_connection", { input, requestId }),
  update: (id: number, input: ResourceConnectionInput) =>
    invoke<ResourceConnection>("update_resource_connection", { id, input }),
  remove: (id: number) => invoke<boolean>("delete_resource_connection", { id }),
  capabilities: (request: ResourceConnectionCapabilityRequest) =>
    invoke<ResourceCapabilities>("get_resource_connection_capabilities", { request }),
};
