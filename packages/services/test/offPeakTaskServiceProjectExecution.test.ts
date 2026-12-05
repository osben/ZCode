import { describe, expect, it, vi } from "vitest";
import { OffPeakTaskService } from "../src/session/offPeakTaskService.js";
import type { OffPeakTaskServiceDeps } from "../src/session/offPeakTaskService.js";

const selection = {
  providerId: "account:bigmodel-offpeak-idle-plan",
  modelId: "GLM-5.3",
  options: { reasoningLevel: "high" },
};

function createService(overrides: Partial<OffPeakTaskServiceDeps> = {}) {
  const create = vi.fn(async (params: Record<string, unknown>) => ({
    offPeakTaskId: "offpeak-test",
    ...params,
  }));
  const deps = {
    repo: {
      create,
      hasActiveBoundTask: vi.fn(async () => false),
      updateSchedulingSnapshot: vi.fn(async () => undefined),
    },
    prepareProjectExecution: vi.fn(async (projectId: string) => ({
      projectId,
      hostId: "local",
      workspacePath: "/workspace/project-a",
      workspaceIdentity: undefined,
      additionalDirectories: ["/workspace/extra"],
    })),
    client: {
      takeTicket: vi.fn(async () => ({
        ticketId: "ticket-1",
        registeredAt: 1,
        state: "queued" as const,
      })),
    },
    resolveCodingPlanSupport: vi.fn(),
    resolveTelemetryProviderName: vi.fn(async () => "example.test"),
    resolveModelSelection: vi.fn(async () => ({ ok: true as const, selection })),
    logger: { debug: vi.fn(), info: vi.fn(), warn: vi.fn(), error: vi.fn() },
    ...overrides,
  };
  // The sync loop and scheduler wake are not under test; only the create path runs.
  const service = new OffPeakTaskService(deps as unknown as OffPeakTaskServiceDeps);
  vi.spyOn(service, "ensureSyncScheduled" as never).mockImplementation((() => undefined) as never);
  return { service, deps, create };
}

const formParams = {
  projectId: "project-a",
  title: "Form task",
  prompt: "Summarize today's changes",
  permissionMode: "build",
  modelSelection: selection,
  workspacePath: "/workspace/project-a",
} as const;

describe("OffPeakTaskService create from a project", () => {
  it("freezes the project execution snapshot into the persisted task", async () => {
    const { service, deps, create } = createService();

    const result = await service.createTask({ ...formParams } as never);

    expect(result.ok).toBe(true);
    expect(deps.prepareProjectExecution).toHaveBeenCalledWith("project-a");
    expect(create).toHaveBeenCalledWith(
      expect.objectContaining({
        projectId: "project-a",
        hostId: "local",
        workspacePath: "/workspace/project-a",
        additionalDirectories: ["/workspace/extra"],
      }),
      expect.anything(),
    );
    expect(deps.client.takeTicket).toHaveBeenCalledTimes(1);
  });

  it("reports client_validation without taking a ticket when the project cannot be prepared", async () => {
    const { service, deps } = createService({
      prepareProjectExecution: vi.fn(async () => {
        throw new Error("project.not-found");
      }),
    });

    const result = await service.createTask({ ...formParams } as never);

    expect(result).toMatchObject({ ok: false, failureStage: "client_validation" });
    expect(deps.client.takeTicket).not.toHaveBeenCalled();
  });
});
