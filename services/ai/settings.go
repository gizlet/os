package main

// The settings the launcher opens for Gizlet AI: "gizlet-ai settings
// show|set ID VALUE|press ID", which bin/gizlet-ai-settings (settings/) runs
// and draws full screen. show prints the page's rows as JSON; set changes the
// OpenAI key or a model; press starts or stops pairing a phone, which serves
// the setup form while the settings stay open.

import (
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/netip"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// pairingFile, in the state folder, describes a pairing session while it runs.
const pairingFile = ".pairing.json"

type pairingInfo struct {
	PID      int       `json:"pid"`
	Boot     string    `json:"boot,omitempty"`
	Started  string    `json:"started,omitempty"`
	Link     string    `json:"link"`
	Deadline time.Time `json:"deadline"`
}

type row struct {
	Type    string `json:"type"`
	ID      string `json:"id,omitempty"`
	Label   string `json:"label"`
	Value   any    `json:"value,omitempty"`
	Body    string `json:"body,omitempty"`
	URL     string `json:"url,omitempty"`
	Danger  bool   `json:"danger,omitempty"`
	Secret  bool   `json:"secret,omitempty"`
	Max     int    `json:"max,omitempty"`
	Confirm string `json:"confirm,omitempty"`
}

type page struct {
	Rows    []row `json:"rows"`
	Refresh int   `json:"refresh"`
}

var texts = map[string][2]string{
	"openai":        {"OpenAI", "OpenAI"},
	"unset":         {"Not set up", "尚未设置"},
	"unset.body":    {"Pair a phone to enter your OpenAI API key and models, or enter them below.", "用手机配对来填写 OpenAI API Key 和模型，或在下方直接填写。"},
	"ready":         {"Ready", "可以使用"},
	"incomplete":    {"Incomplete", "未填完整"},
	"status":        {"Status", "状态"},
	"pair":          {"Pair a phone", "用手机配对"},
	"scan":          {"Scan with a phone on the same Wi-Fi and enter your OpenAI key", "用同一 Wi-Fi 下的手机扫码，填写 OpenAI Key"},
	"pairing":       {"Waiting for your phone", "等待手机填写"},
	"pairing.body":  {"The link works for five minutes. The phone's browser may ask you to trust the handheld's temporary certificate.", "链接五分钟内有效。手机浏览器可能会提示信任掌机的临时证书。"},
	"stop":          {"Stop pairing", "停止配对"},
	"key":           {"API key", "API Key"},
	"chat":          {"Chat model", "对话模型"},
	"speech":        {"Speech model", "语音模型"},
	"apps":          {"For apps", "供应用使用"},
	"gateway":       {"Gateway", "网关"},
	"err.field":     {"Use letters, digits and symbols without spaces.", "只能填写字母、数字和符号，不能有空格。"},
	"err.network":   {"Connect to Wi-Fi first: pairing needs the handheld's local address.", "请先连接 Wi-Fi：配对需要掌机的局域网地址。"},
	"err.pairstart": {"Pairing did not start: ", "无法开始配对："},
}

func text(lang, key string) string {
	if strings.HasPrefix(lang, "zh") {
		return texts[key][1]
	}
	return texts[key][0]
}

// readSettings reads the configuration as saved, complete or not.
func readSettings(state string) configuration {
	var config configuration
	if data, err := os.ReadFile(filepath.Join(state, "openai.json")); err == nil {
		_ = json.Unmarshal(data, &config)
	}
	return config
}

// runningPairing is the pairing session that is running, if one is.
func runningPairing(state string) *pairingInfo {
	data, err := os.ReadFile(filepath.Join(state, pairingFile))
	if err != nil {
		return nil
	}
	var info pairingInfo
	if json.Unmarshal(data, &info) != nil || info.PID <= 0 || time.Now().After(info.Deadline) || syscall.Kill(info.PID, 0) != nil ||
		info.Boot != bootID() || info.Started != processStart(info.PID) {
		os.Remove(filepath.Join(state, pairingFile))
		return nil
	}
	return &info
}

// bootID names this boot, so a record left from an earlier one is stale. It
// is empty where /proc does not provide it.
func bootID() string {
	data, err := os.ReadFile("/proc/sys/kernel/random/boot_id")
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(data))
}

// processStart is when a process started, in clock ticks since boot, so a
// reused process ID is not taken for the session. It is empty where /proc
// does not provide it.
func processStart(pid int) string {
	data, err := os.ReadFile("/proc/" + strconv.Itoa(pid) + "/stat")
	if err != nil {
		return ""
	}
	end := strings.LastIndexByte(string(data), ')')
	if end < 0 {
		return ""
	}
	fields := strings.Fields(string(data[end+1:]))
	if len(fields) < 20 {
		return ""
	}
	return fields[19]
}

func buildPage(lang string, config configuration, pairing *pairingInfo) page {
	t := func(key string) string { return text(lang, key) }
	rows := []row{{Type: "section", Label: t("openai")}}
	refresh := 10
	set := config.Key != "" || config.ChatModel != "" || config.SpeechModel != ""
	switch {
	case pairing != nil:
		rows = append(rows,
			row{Type: "link", Label: t("scan"), URL: pairing.Link},
			row{Type: "notice", Label: t("pairing"), Body: t("pairing.body")},
			row{Type: "button", ID: "stop", Label: t("stop"), Danger: true})
		refresh = 2
	case !set:
		rows = append(rows, row{Type: "notice", Label: t("unset"), Body: t("unset.body")}, row{Type: "button", ID: "pair", Label: t("pair")})
	default:
		status := t("ready")
		if !config.valid() {
			status = t("incomplete")
		}
		rows = append(rows, row{Type: "info", Label: t("status"), Value: status}, row{Type: "button", ID: "pair", Label: t("pair")})
	}
	key := ""
	if config.Key != "" {
		key = "set"
	}
	rows = append(rows,
		row{Type: "text", ID: "api_key", Label: t("key"), Value: key, Secret: true, Max: 512},
		row{Type: "text", ID: "chat_model", Label: t("chat"), Value: config.ChatModel, Max: 256},
		row{Type: "text", ID: "speech_model", Label: t("speech"), Value: config.SpeechModel, Max: 256},
		row{Type: "section", Label: t("apps")},
		row{Type: "info", Label: t("gateway"), Value: "http://" + bindAddress + "/v1"},
	)
	return page{Rows: rows, Refresh: refresh}
}

// localIPv4 is the handheld's private IPv4 address on its network, for the pairing link.
func localIPv4() (netip.Addr, error) {
	interfaces, err := net.Interfaces()
	if err != nil {
		return netip.Addr{}, err
	}
	for _, i := range interfaces {
		if i.Flags&net.FlagUp == 0 || i.Flags&net.FlagLoopback != 0 {
			continue
		}
		addresses, _ := i.Addrs()
		for _, a := range addresses {
			prefix, err := netip.ParsePrefix(a.String())
			if err == nil && prefix.Addr().Is4() && prefix.Addr().IsPrivate() {
				return prefix.Addr(), nil
			}
		}
	}
	return netip.Addr{}, errors.New("no private IPv4 address")
}

// startPairing starts a pairing session in the background and waits for its link. The
// session stays in the settings program's process group, so it ends when they close.
var startPairing = func(state string) error {
	ip, err := localIPv4()
	if err != nil {
		return errNoNetwork
	}
	self, err := os.Executable()
	if err != nil {
		return err
	}
	cmd := exec.Command(self, "pair-session", ip.String())
	cmd.Env = append(os.Environ(), "GIZLET_STATE_DIR="+state)
	if err := cmd.Start(); err != nil {
		return err
	}
	exited := make(chan error, 1)
	go func() { exited <- cmd.Wait() }()
	for deadline := time.Now().Add(5 * time.Second); time.Now().Before(deadline); {
		if runningPairing(state) != nil {
			return nil
		}
		select {
		case err := <-exited:
			if err == nil {
				err = errors.New("it exited")
			}
			return err
		case <-time.After(100 * time.Millisecond):
		}
	}
	return errors.New("no link after five seconds")
}

var errNoNetwork = errors.New("no network")

func runSettings(state, lang string, args []string) (string, error) {
	t := func(key string) string { return text(lang, key) }
	switch {
	case len(args) == 1 && args[0] == "show":
		data, err := json.Marshal(buildPage(lang, readSettings(state), runningPairing(state)))
		return string(data), err
	case len(args) == 2 && args[0] == "press" && args[1] == "pair":
		if runningPairing(state) != nil {
			return "", nil
		}
		if err := startPairing(state); errors.Is(err, errNoNetwork) {
			return "", errors.New(t("err.network"))
		} else if err != nil {
			return "", errors.New(t("err.pairstart") + err.Error())
		}
		return "", nil
	case len(args) == 2 && args[0] == "press" && args[1] == "stop":
		if info := runningPairing(state); info != nil {
			_ = syscall.Kill(info.PID, syscall.SIGTERM)
		}
		return "", nil
	case len(args) == 3 && args[0] == "set":
		config := readSettings(state)
		value := strings.TrimSpace(args[2])
		limit := 256
		switch args[1] {
		case "api_key":
			config.Key, limit = value, 512
		case "chat_model":
			config.ChatModel = value
		case "speech_model":
			config.SpeechModel = value
		default:
			return "", fmt.Errorf("unknown setting %q", args[1])
		}
		if value == "" {
			return "", nil
		}
		if !validField(value, limit) {
			return "", errors.New(t("err.field"))
		}
		return "", saveConfig(state, config)
	}
	return "", fmt.Errorf("unknown settings command %q", strings.Join(args, " "))
}

// writePairing records the running session for show, until removed.
func writePairing(state, link string, deadline time.Time) error {
	data, err := json.Marshal(pairingInfo{PID: os.Getpid(), Boot: bootID(), Started: processStart(os.Getpid()), Link: link, Deadline: deadline})
	if err != nil {
		return err
	}
	temporary := filepath.Join(state, pairingFile+"."+strconv.Itoa(os.Getpid()))
	if err := os.WriteFile(temporary, data, 0o600); err != nil {
		return err
	}
	return os.Rename(temporary, filepath.Join(state, pairingFile))
}
