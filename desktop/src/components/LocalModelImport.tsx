import { FolderOpen, Import, RotateCw } from "lucide-react";
import { useEffect, useState } from "react";
import { Button, Card, Select, TextField, useToast } from "@/components/ui";
import { api, errorMessage } from "@/lib/api";
import { useStore } from "@/lib/store";

/**
 * Lets users with a local Whisper `.bin` file or Parakeet folder use it offline
 * without downloading from Hugging Face (e.g. behind a corporate proxy).
 */
export function LocalModelImport({
  defaultExpanded = false,
  compact = false,
}: {
  defaultExpanded?: boolean;
  compact?: boolean;
}) {
  const { models, refreshModels } = useStore();
  const toast = useToast();
  const [open, setOpen] = useState(defaultExpanded);
  const [modelsDir, setModelsDir] = useState<string>("");
  const [selectedId, setSelectedId] = useState<string>(() => models[0]?.id ?? "base");
  const [sourcePath, setSourcePath] = useState("");
  const [importing, setImporting] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (!open || modelsDir) return;
    api
      .getModelsDir()
      .then(setModelsDir)
      .catch(() => {});
  }, [open, modelsDir]);

  useEffect(() => {
    if (!models.some((m) => m.id === selectedId) && models.length > 0) {
      setSelectedId(models[0].id);
    }
  }, [models, selectedId]);

  const target = models.find((m) => m.id === selectedId);
  const isParakeet = target?.engine === "parakeet";

  const handleOpenFolder = async () => {
    setError(undefined);
    try {
      await api.openModelsDir();
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const handleRefresh = async () => {
    setError(undefined);
    setRefreshing(true);
    try {
      await refreshModels();
      toast("Checked models folder");
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setRefreshing(false);
    }
  };

  const handleImport = async () => {
    if (!sourcePath.trim() || !selectedId) return;
    setError(undefined);
    setImporting(true);
    try {
      await api.importModel(selectedId, sourcePath);
      setSourcePath("");
      await refreshModels();
      toast(`Imported ${target?.name ?? "model"}`);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setImporting(false);
    }
  };

  if (!open) {
    return (
      <div className={compact ? "mt-4 text-center" : undefined}>
        <button
          type="button"
          onClick={() => setOpen(true)}
          className="type-small font-medium text-ink-secondary underline-offset-4 hover:text-ink hover:underline"
        >
          Already have a local model or can&apos;t reach Hugging Face?
        </button>
      </div>
    );
  }

  return (
    <Card className={compact ? "mt-4 space-y-4" : "space-y-4"}>
      <div className="flex items-start justify-between gap-3">
        <div>
          <h3 className="type-label">Use a local model</h3>
          <p className="mt-0.5 type-small text-ink-secondary">
            Import an existing model file or drop files directly into SpeakType&apos;s models folder.
          </p>
        </div>
        {!defaultExpanded && (
          <Button variant="ghost" size="sm" onClick={() => setOpen(false)}>
            Hide
          </Button>
        )}
      </div>

      <div className="flex flex-wrap items-center gap-2">
        <Button variant="secondary" size="sm" icon={FolderOpen} onClick={handleOpenFolder}>
          Open models folder
        </Button>
        <Button variant="ghost" size="sm" icon={RotateCw} loading={refreshing} onClick={handleRefresh}>
          Check folder
        </Button>
        {modelsDir && <span className="min-w-0 flex-1 truncate type-caption text-ink-muted">{modelsDir}</span>}
      </div>

      <div className="grid grid-cols-1 gap-2 sm:grid-cols-[180px_minmax(0,1fr)_auto]">
        <Select
          aria-label="Target model"
          value={selectedId}
          onChange={setSelectedId}
          options={models.map((m) => ({ value: m.id, label: m.name }))}
        />
        <TextField
          value={sourcePath}
          onChange={(e) => setSourcePath(e.target.value)}
          placeholder={isParakeet ? "/path/to/parakeet-folder" : "/path/to/ggml-base.bin"}
          aria-label="Local model path"
        />
        <Button
          variant="primary"
          icon={Import}
          loading={importing}
          disabled={!sourcePath.trim() || !selectedId}
          onClick={handleImport}
        >
          Import
        </Button>
      </div>

      {error && <p className="type-small text-danger">{error}</p>}
    </Card>
  );
}
