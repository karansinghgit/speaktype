import { describe, expect, it } from "vitest";
import type { ModelStatus } from "@/lib/api";
import { defaultOnboardingModelId, sortOnboardingModels } from "./modelOptions";

function stubModel(id: string, downloaded = false): ModelStatus {
  return {
    id,
    name: id,
    engine: "whisper",
    sizeMb: 100,
    downloadMb: 100,
    acceleratorMb: 0,
    accelerator: "none",
    englishOnly: false,
    languages: null,
    description: "",
    speed: 8,
    accuracy: 8,
    minRamGb: 2,
    downloaded,
    downloading: false,
  };
}

describe("onboarding model options", () => {
  it("prefers downloaded, then recommended, then base", () => {
    const models = [stubModel("parakeet-tdt-v3"), stubModel("base"), stubModel("tiny")];
    expect(defaultOnboardingModelId(models, "parakeet-tdt-v3")).toBe("parakeet-tdt-v3");
    expect(defaultOnboardingModelId(models, "missing")).toBe("base");

    const withTinyInstalled = [stubModel("parakeet-tdt-v3"), stubModel("base"), stubModel("tiny", true)];
    expect(defaultOnboardingModelId(withTinyInstalled, "parakeet-tdt-v3")).toBe("tiny");
  });

  it("sorts downloaded and recommended models first without scrambling the rest", () => {
    const models = [
      stubModel("large-v3-turbo"),
      stubModel("parakeet-tdt-v3"),
      stubModel("base"),
      stubModel("tiny", true),
    ];
    expect(sortOnboardingModels(models, "parakeet-tdt-v3").map((m) => m.id)).toEqual([
      "tiny",
      "parakeet-tdt-v3",
      "large-v3-turbo",
      "base",
    ]);
  });
});
