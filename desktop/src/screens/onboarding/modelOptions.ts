import type { ModelStatus } from "@/lib/api";

/** Picks the best default model shown first in onboarding. */
export function defaultOnboardingModelId(models: ModelStatus[], recommendedId?: string): string {
  const downloaded = models.find((m) => m.downloaded);
  if (downloaded) return downloaded.id;
  if (recommendedId && models.some((m) => m.id === recommendedId)) return recommendedId;
  return models.find((m) => m.id === "base")?.id ?? models[0]?.id ?? "";
}

/** Places downloaded and recommended models first while preserving catalog order. */
export function sortOnboardingModels(models: ModelStatus[], recommendedId?: string): ModelStatus[] {
  return [...models].sort((a, b) => {
    const rank = (m: ModelStatus) => (m.downloaded ? 0 : m.id === recommendedId ? 1 : 2);
    return rank(a) - rank(b);
  });
}
