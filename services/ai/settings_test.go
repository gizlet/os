package main

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func show(t *testing.T, state, lang string) page {
	t.Helper()
	out, err := runSettings(state, lang, []string{"show"})
	if err != nil {
		t.Fatal(err)
	}
	var p page
	if err := json.Unmarshal([]byte(out), &p); err != nil {
		t.Fatal(err)
	}
	return p
}

func find(p page, id string) *row {
	for i := range p.Rows {
		if p.Rows[i].ID == id {
			return &p.Rows[i]
		}
	}
	return nil
}

func TestSettingsSetEachField(t *testing.T) {
	state := t.TempDir()
	p := show(t, state, "en")
	if p.Rows[1].Type != "notice" || find(p, "pair") == nil || find(p, "api_key").Value != "" {
		t.Errorf("an empty configuration: %+v", p.Rows)
	}
	if _, err := runSettings(state, "en", []string{"set", "chat_model", "gpt-4o-mini"}); err != nil {
		t.Fatal(err)
	}
	if _, err := loadConfig(state); err == nil {
		t.Error("an incomplete configuration is not one the gateway uses")
	}
	p = show(t, state, "zh-CN")
	if p.Rows[1].Value != "未填完整" || find(p, "chat_model").Value != "gpt-4o-mini" {
		t.Errorf("incomplete: %+v", p.Rows)
	}
	for id, value := range map[string]string{"api_key": "sk-test", "speech_model": "gpt-4o-mini-tts"} {
		if _, err := runSettings(state, "en", []string{"set", id, value}); err != nil {
			t.Fatal(err)
		}
	}
	config, err := loadConfig(state)
	if err != nil || config != (configuration{"sk-test", "gpt-4o-mini", "gpt-4o-mini-tts"}) {
		t.Errorf("config = %+v, %v", config, err)
	}
	p = show(t, state, "en")
	if p.Rows[1].Value != "Ready" || find(p, "api_key").Value != "set" || !find(p, "api_key").Secret {
		t.Errorf("ready: %+v", p.Rows)
	}
	if strings.Contains(mustJSON(t, p), "sk-test") {
		t.Error("the page shows the key")
	}
	if info, _ := os.Stat(filepath.Join(state, "openai.json")); info.Mode().Perm() != 0o600 {
		t.Errorf("openai.json mode %v", info.Mode())
	}
	if _, err := runSettings(state, "en", []string{"set", "chat_model", "two words"}); err == nil || !strings.Contains(err.Error(), "without spaces") {
		t.Errorf("a model with a space: %v", err)
	}
	if _, err := runSettings(state, "en", []string{"set", "api_key", ""}); err != nil || readSettings(state).Key != "sk-test" {
		t.Errorf("an empty submission keeps the key: %v", err)
	}
	if _, err := runSettings(state, "en", []string{"set", "nope", "x"}); err == nil {
		t.Error("an unknown setting")
	}
}

func mustJSON(t *testing.T, v any) string {
	data, err := json.Marshal(v)
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

func TestSettingsPairing(t *testing.T) {
	state := t.TempDir()
	start := startPairing
	t.Cleanup(func() { startPairing = start })
	startPairing = func(state string) error {
		return writePairing(state, "https://192.168.1.20:4444/secret", time.Now().Add(time.Minute))
	}
	if _, err := runSettings(state, "en", []string{"press", "pair"}); err != nil {
		t.Fatal(err)
	}
	p := show(t, state, "en")
	if p.Rows[1].Type != "link" || p.Rows[1].URL != "https://192.168.1.20:4444/secret" || find(p, "stop") == nil || p.Refresh != 2 {
		t.Errorf("pairing: %+v", p)
	}
	// A session whose process is gone or whose link expired is not shown.
	data, _ := json.Marshal(pairingInfo{PID: 1 << 30, Link: "x", Deadline: time.Now().Add(time.Minute)})
	os.WriteFile(filepath.Join(state, pairingFile), data, 0o600)
	if runningPairing(state) != nil {
		t.Error("a session of a process that is gone")
	}
	// Nor one whose process ID now belongs to another process or boot.
	for _, stale := range []pairingInfo{
		{PID: os.Getpid(), Boot: bootID(), Started: "1", Link: "x", Deadline: time.Now().Add(time.Minute)},
		{PID: os.Getpid(), Boot: "an-earlier-boot", Started: processStart(os.Getpid()), Link: "x", Deadline: time.Now().Add(time.Minute)},
	} {
		data, _ := json.Marshal(stale)
		os.WriteFile(filepath.Join(state, pairingFile), data, 0o600)
		if runningPairing(state) != nil {
			t.Errorf("a stale session: %+v", stale)
		}
	}
	writePairing(state, "x", time.Now().Add(-time.Second))
	if runningPairing(state) != nil {
		t.Error("an expired session")
	}
	startPairing = func(string) error { return errNoNetwork }
	if _, err := runSettings(state, "zh-CN", []string{"press", "pair"}); err == nil || !strings.Contains(err.Error(), "请先连接 Wi-Fi") {
		t.Errorf("no network: %v", err)
	}
	startPairing = func(string) error { return errors.New("boom") }
	if _, err := runSettings(state, "en", []string{"press", "pair"}); err == nil || err.Error() != "Pairing did not start: boom" {
		t.Errorf("failed start: %v", err)
	}
}
