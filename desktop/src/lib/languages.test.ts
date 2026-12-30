import { describe, expect, it } from "vitest";
import { chooseLanguage, LANGUAGES, languageChoices, needsLanguageChoice } from "./languages";

const tinyAsr = { languages: ["en", "ru", "uk"], requiresLanguage: true };
const parakeet = { languages: ["en", "de"], requiresLanguage: false };

describe("languageChoices", () => {
  it("offers only the model's languages when one is required", () => {
    expect(languageChoices(tinyAsr).map(([code]) => code)).toEqual(["en", "ru", "uk"]);
  });

  it("offers every language otherwise", () => {
    expect(languageChoices(parakeet)).toBe(LANGUAGES);
    expect(languageChoices(undefined)).toBe(LANGUAGES);
  });
});

describe("needsLanguageChoice", () => {
  it("asks when the model can't use the current setting", () => {
    expect(needsLanguageChoice(tinyAsr, "auto")).toBe(true);
    expect(needsLanguageChoice(tinyAsr, "de")).toBe(true);
    expect(needsLanguageChoice(tinyAsr, "uk")).toBe(false);
  });

  it("never asks for models that treat it as a hint", () => {
    expect(needsLanguageChoice(parakeet, "auto")).toBe(false);
    expect(needsLanguageChoice(parakeet, "hi")).toBe(false);
    expect(needsLanguageChoice(undefined, "auto")).toBe(false);
  });
});

describe("chooseLanguage", () => {
  it("moves the language to the front of the last five", () => {
    const settings = { recentLanguages: ["de", "fr", "ru", "es", "hi"] };
    expect(chooseLanguage(settings, "ru").recentLanguages).toEqual(["ru", "de", "fr", "es", "hi"]);
    expect(chooseLanguage(settings, "uk").recentLanguages).toEqual(["uk", "de", "fr", "ru", "es"]);
  });

  it("doesn't remember automatic detection", () => {
    expect(chooseLanguage({ recentLanguages: ["de"] }, "auto")).toEqual({ language: "auto", recentLanguages: ["de"] });
  });
});
