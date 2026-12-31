import { ArrowDown, ArrowLeft, ArrowRight, Check, Feather, Lock, RotateCw, X, Zap, type LucideIcon } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { LogoMark } from "@/components/brand/LogoMark";
import { PillPreview } from "@/components/brand/PillPreview";
import { HotkeyPicker } from "@/components/settings/HotkeyPicker";
import { PermissionList } from "@/components/PermissionList";
import { Badge, Button, Card, IconButton, IconTile, ProgressBar } from "@/components/ui";
import { api, type ImportSummary, type ModelStatus } from "@/lib/api";
import { cn } from "@/lib/cn";
import { accuracyTier, describeImport, formatLanguages, formatModelSize, speedTier } from "@/lib/format";
import { useDeviceReport } from "@/lib/hooks";
import { useStore } from "@/lib/store";
import { defaultOnboardingModelId, sortOnboardingModels } from "./modelOptions";

type Step = "welcome" | "permissions" | "model" | "ready";

export function OnboardingScreen() {
  const { status, models, updateSettings } = useStore();
  const steps: Step[] = ["welcome", ...(status.os === "macos" ? (["permissions"] as Step[]) : []), "model", "ready"];
  const [index, setIndex] = useState(0);
  // Set when this install brought over data from SpeakType 1.
  const [imported, setImported] = useState<ImportSummary | null>(null);
  useEffect(() => {
    api
      .getLegacyStatus()
      .then((status) => setImported(status.imported))
      .catch(() => {});
  }, []);
  const step = steps[index];
  const back = () => setIndex((i) => Math.max(0, i - 1));
  const next = () => setIndex((i) => Math.min(steps.length - 1, i + 1));
  const finish = () => updateSettings({ hasCompletedOnboarding: true, hasShownModelPrompt: true });
  // Dictation can't work without a model, so the model step can't be skipped.
  const blocked = step === "model" && !models.some((m) => m.downloaded);

  return (
    <div className="relative flex h-full flex-col bg-app">
      <div className="pointer-events-none absolute inset-x-0 top-0 h-[70%] bg-glow" />

      <header data-tauri-drag-region className="relative flex h-14 shrink-0 items-center justify-center">
        <div className="pointer-events-none flex items-center gap-2">
          <LogoMark className="size-6" />
          <span className="type-label">SpeakType</span>
        </div>
      </header>

      <div key={step} className="relative flex flex-1 animate-fade-in flex-col items-center overflow-y-auto px-10">
        <div className="my-auto w-full max-w-[600px] py-8">
          {step === "welcome" && <Welcome imported={imported} />}
          {step === "permissions" && <Permissions />}
          {step === "model" && <ModelStep />}
          {step === "ready" && <Ready />}
        </div>
      </div>

      <footer className="relative flex shrink-0 items-center px-8 pt-4 pb-7">
        <div className="flex-1">
          {index > 0 && (
            <Button variant="ghost" icon={ArrowLeft} onClick={back}>
              Back
            </Button>
          )}
        </div>
        <div className="flex gap-1.5">
          {steps.map((s, i) => (
            <span
              key={s}
              className={cn(
                "h-1.5 rounded-full transition-all duration-300 ease-out-soft",
                i === index ? "w-6 bg-primary" : "w-1.5 bg-line-strong",
              )}
            />
          ))}
        </div>
        <div className="flex flex-1 justify-end">
          {step === "ready" ? (
            <Button variant="accent" size="lg" onClick={finish}>
              Start dictating
              <ArrowRight size={16} />
            </Button>
          ) : (
            <Button
              variant="accent"
              size="lg"
              disabled={blocked}
              title={blocked ? "Download a model to continue" : undefined}
              onClick={next}
            >
              {step === "welcome" ? "Get started" : "Continue"}
              <ArrowRight size={16} />
            </Button>
          )}
        </div>
      </footer>
    </div>
  );
}

function StepHeader({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="text-center">
      <h1 className="type-display">{title}</h1>
      {children && <p className="mx-auto mt-3 max-w-[460px] type-body-lg text-ink-secondary">{children}</p>}
    </div>
  );
}

function Welcome({ imported }: { imported: ImportSummary | null }) {
  const features: { icon: LucideIcon; title: string; description: string }[] = [
    { icon: Lock, title: "Private", description: "Your voice never leaves this computer." },
    { icon: Zap, title: "Fast", description: "Speech becomes text in about a second." },
    { icon: Feather, title: "Lightweight", description: "Tiny footprint, easy on your battery." },
  ];
  return (
    <div className="flex flex-col items-center">
      <PillPreview className="mb-10" />
      {imported ? (
        <StepHeader title="Welcome back!">
          We brought over {describeImport(imported)} from SpeakType 1. A few quick steps and you're dictating again.
        </StepHeader>
      ) : (
        <StepHeader title="Welcome to SpeakType!">
          Hold a key, speak naturally, and your words appear in whatever app you're using.
        </StepHeader>
      )}
      <div className="mt-12 grid w-full grid-cols-3 gap-3">
        {features.map(({ icon, title, description }) => (
          <Card key={title} interactive padding="lg" className="flex flex-col items-center text-center">
            <IconTile icon={icon} tone="brand" size="md" />
            <h3 className="mt-4 type-section">{title}</h3>
            <p className="mt-1.5 type-body text-ink-secondary">{description}</p>
          </Card>
        ))}
      </div>
    </div>
  );
}

function Permissions() {
  return (
    <>
      <StepHeader title="Allow access">
        SpeakType only listens while you dictate, and types the result where your cursor is.
      </StepHeader>
      <div className="mt-10">
        <PermissionList />
      </div>
    </>
  );
}

function ModelStep() {
  const { settings, models, progress, downloadModel, downloadErrors, updateSettings } = useStore();
  const report = useDeviceReport();
  const recommendedId = report?.recommendation.modelId;
  const sorted = sortOnboardingModels(models, recommendedId);
  const [focusedId, setFocusedId] = useState<string>(() => defaultOnboardingModelId(models, recommendedId));
  const selectedId = models.some((m) => m.id === settings.selectedModel && m.downloaded)
    ? settings.selectedModel
    : models.some((m) => m.id === focusedId)
      ? focusedId
      : defaultOnboardingModelId(models, recommendedId);
  const anyDownloading = models.some((m) => m.downloading);

  useEffect(() => {
    if (!models.some((m) => m.downloaded) && recommendedId) {
      setFocusedId(recommendedId);
    }
  }, [models, recommendedId]);

  const choose = (model: ModelStatus) => {
    setFocusedId(model.id);
    if (model.downloaded) {
      updateSettings({ selectedModel: model.id }).catch(() => {});
    }
  };

  return (
    <>
      <StepHeader title="Get a speech model">
        Transcription happens on your computer. Pick any model below to get started; you can switch any time.
      </StepHeader>

      <Card padding="none" className="mt-8 max-h-[320px] overflow-y-auto">
        <div role="radiogroup" aria-label="Speech model" className="divide-y divide-line-subtle">
          {sorted.map((model) => {
          const isSelected = model.id === selectedId;
          const isRecommended = model.id === recommendedId;
          const p = progress[model.id];
          const fraction = p && p.total ? p.downloaded / p.total : 0;
          const error = !model.downloaded && !model.downloading ? downloadErrors[model.id] : undefined;
          const failed = Boolean(error);

          return (
            <div
              key={model.id}
              role="radio"
              aria-checked={isSelected}
              tabIndex={0}
              onClick={() => choose(model)}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  choose(model);
                }
              }}
              className={cn(
                "cursor-pointer px-4 py-3.5 transition-colors first:rounded-t-card last:rounded-b-card",
                isSelected ? "bg-accent-soft/40" : "hover:bg-hover/50",
              )}
            >
              <div className="flex items-center gap-3.5">
                <span
                  aria-hidden
                  className={cn(
                    "grid size-[18px] shrink-0 place-items-center rounded-full transition-colors",
                    model.downloaded && isSelected
                      ? "bg-primary text-accent"
                      : isSelected
                        ? "border-2 border-accent"
                        : "border-[1.5px] border-line-strong",
                  )}
                >
                  {model.downloaded && isSelected && <Check size={11} strokeWidth={3} />}
                  {!model.downloaded && isSelected && <span className="size-2 rounded-full bg-accent" />}
                </span>

                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                    <span className="type-label">{model.name}</span>
                    {isRecommended && <Badge tone="accent">Recommended</Badge>}
                  </div>
                  <p className="mt-0.5 type-caption text-ink-muted">
                    {formatLanguages(model)} · {speedTier(model.speed)} · {accuracyTier(model.accuracy)} ·{" "}
                    {formatModelSize(model.downloaded ? model.sizeMb : model.downloadMb)}
                  </p>
                  {model.downloading && <ProgressBar value={fraction} className="mt-2 h-1" />}
                </div>

                <div className="shrink-0" onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()}>
                  {model.downloaded ? (
                    <Badge tone="success" icon={Check}>
                      Ready
                    </Badge>
                  ) : model.downloading ? (
                    <div className="flex items-center gap-2">
                      <span className="type-small font-medium text-ink-secondary tabular-nums">
                        {Math.round(fraction * 100)}%
                      </span>
                      <IconButton
                        icon={X}
                        label={`Cancel ${model.name} download`}
                        size="sm"
                        onClick={() => api.cancelDownload(model.id)}
                      />
                    </div>
                  ) : (
                    <Button
                      variant={isSelected || isRecommended ? "accent" : "secondary"}
                      size="sm"
                      icon={failed ? RotateCw : ArrowDown}
                      onClick={() => {
                        setFocusedId(model.id);
                        downloadModel(model.id);
                      }}
                    >
                      {failed ? "Try again" : "Download"}
                    </Button>
                  )}
                </div>
              </div>

              {error && <p className="mt-2 pl-8 type-small text-danger">{error}</p>}
            </div>
          );
          })}
        </div>
      </Card>

      {!models.some((m) => m.downloaded) && (
        <p className="mt-4 text-center type-small text-ink-muted">
          {anyDownloading ? "You can continue once a download finishes." : "Download a model to continue."}
        </p>
      )}
    </>
  );
}

function Ready() {
  const { settings } = useStore();
  return (
    <>
      <StepHeader title="Pick your hotkey">
        Click into any text field, {settings.recordingMode === "hold" ? "hold" : "press"} it and speak.
      </StepHeader>
      <Card className="mt-10 flex flex-col items-center gap-4 py-8">
        <HotkeyPicker />
        <p className="type-small text-ink-muted">You can change this later in Settings.</p>
      </Card>
    </>
  );
}
