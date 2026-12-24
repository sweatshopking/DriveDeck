package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/netip"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
)

// What both sides must agree on. A newer app that meets an older helper (or the other way round) sees it
// in STATUS; nothing that's there now may change its meaning.
const protocol = 1

// How long a connection may take to be made, start of Tailscale included.
const patience = 20 * time.Second

type helper struct {
	ts    *tsnet.Server
	lc    *local.Client
	ready chan struct{} // closed once lc is there, or failed says why not
	fail  error

	busy atomic.Int64 // connections that are open
	last atomic.Int64 // when one was there last (Unix seconds)
	// awake is set for as long as someone uses it
	mu sync.Mutex
}

func newHelper(dir, name, control string, noisy bool) *helper {
	h := &helper{ready: make(chan struct{})}
	h.last.Store(time.Now().Unix())
	h.ts = &tsnet.Server{Dir: dir, Hostname: name, ControlURL: control, UserLogf: func(string, ...any) {}}
	if noisy {
		h.ts.UserLogf, h.ts.Logf = log.Printf, log.Printf
	}
	go func() {
		defer close(h.ready)
		if h.fail = h.ts.Start(); h.fail != nil {
			return
		}
		if h.lc, h.fail = h.ts.LocalClient(); h.fail != nil {
			return
		}
		// Nobody may connect to this device, and servers behind a "subnet router" can be reached.
		_, h.fail = h.lc.EditPrefs(context.Background(), &ipn.MaskedPrefs{
			Prefs:        ipn.Prefs{ShieldsUp: true, RouteAll: true},
			ShieldsUpSet: true, RouteAllSet: true,
		})
	}()
	return h
}

func (h *helper) close() { h.ts.Close() }

func (h *helper) unused(idle time.Duration) bool {
	return h.busy.Load() == 0 && time.Since(time.Unix(h.last.Load(), 0)) > idle
}

func (h *helper) serve(ln *net.UnixListener) {
	for {
		c, err := ln.AcceptUnix()
		if errors.Is(err, net.ErrClosed) {
			return
		} else if err != nil {
			time.Sleep(100 * time.Millisecond)
			continue
		}
		h.busy.Add(1)
		go func() {
			defer func() {
				c.Close()
				h.last.Store(time.Now().Unix())
				h.busy.Add(-1)
			}()
			if ours(c) {
				h.answer(c)
			}
		}()
	}
}

// ours: is it this person at the other end? (The folder already sees to it. This is the second lock.)
func ours(c *net.UnixConn) bool {
	raw, err := c.SyscallConn()
	if err != nil {
		return false
	}
	ok := false
	raw.Control(func(fd uintptr) {
		who, err := syscall.GetsockoptUcred(int(fd), syscall.SOL_SOCKET, syscall.SO_PEERCRED)
		ok = err == nil && int(who.Uid) == syscall.Getuid()
	})
	return ok
}

// answer reads one line, and does what it says.
func (h *helper) answer(c *net.UnixConn) {
	c.SetReadDeadline(time.Now().Add(10 * time.Second))
	in := bufio.NewReaderSize(c, 1024)
	line, err := in.ReadSlice('\n')
	if err != nil {
		return
	}
	c.SetReadDeadline(time.Time{})
	say := strings.Fields(string(line))
	if len(say) == 0 {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), patience)
	defer cancel()
	switch {
	case say[0] == "CONNECT" && len(say) == 3:
		to, no := h.dial(ctx, say[1], say[2])
		if no != nil {
			no.tell(c)
			return
		}
		defer to.Close()
		if _, err := io.WriteString(c, "OK\n"); err != nil {
			return
		}
		join(c, in, to)
	case say[0] == "STATUS":
		h.status(ctx, c)
	case say[0] == "SIGNIN":
		// (already under way when it started without keys; asked for again after a sign-out or an expired key)
		if h.wait(ctx) == nil {
			if st, err := h.lc.StatusWithoutPeers(ctx); err == nil && st.AuthURL == "" {
				h.lc.StartLoginInteractive(ctx)
				for range 50 {
					if st, err = h.lc.StatusWithoutPeers(ctx); err != nil || st.AuthURL != "" || st.BackendState == ipn.Running.String() {
						break
					}
					time.Sleep(200 * time.Millisecond)
				}
			}
		}
		h.status(ctx, c)
	case say[0] == "SIGNOUT":
		// (Tailscale is told as well, so the device is gone from its list, not only from here)
		if err := h.wait(ctx); err != nil {
			(&no{"failed", err.Error()}).tell(c)
		} else if err := h.lc.Logout(ctx); err != nil {
			(&no{"failed", err.Error()}).tell(c)
		} else {
			io.WriteString(c, "OK\n")
		}
	case say[0] == "BROWSER" && len(say) == 3:
		h.browser(ctx, c, in, say[1], say[2])
	default:
		(&no{"unknown", "this helper doesn't know that"}).tell(c)
	}
}

func (h *helper) wait(ctx context.Context) error {
	select {
	case <-h.ready:
		return h.fail
	case <-ctx.Done():
		return ctx.Err()
	}
}

// no: why there's no connection. The word is for the apps, the rest for their logs.
//
//	signin   someone has to sign in to Tailscale (again)
//	approve  the owner of that Tailscale has to approve this device
//	offline  Tailscale itself can't be reached
//	unknown  no such device or address in this Tailscale
//	refused  the device is there, and nothing answers at that port
//	away     the device doesn't answer
//	failed   something else
type no struct{ word, words string }

func (n *no) tell(c net.Conn) {
	fmt.Fprintf(c, "NO %s %s\n", n.word, strings.ReplaceAll(n.words, "\n", " "))
}

// up waits until Tailscale is connected, but not for a person.
func (h *helper) up(ctx context.Context) *no {
	if err := h.wait(ctx); err != nil {
		return &no{"failed", err.Error()}
	}
	started := time.Now()
	for {
		st, err := h.lc.StatusWithoutPeers(ctx)
		if err != nil {
			return &no{"offline", err.Error()}
		}
		switch {
		case st.BackendState == ipn.Running.String():
			return nil
		case st.BackendState == ipn.NeedsMachineAuth.String():
			return &no{"approve", "the device waits for approval"}
		// (the first moment after a start says so too, before it has looked at its keys)
		case st.BackendState == ipn.NeedsLogin.String() && (st.AuthURL != "" || time.Since(started) > 5*time.Second):
			return &no{"signin", "not signed in"}
		}
		select {
		case <-ctx.Done():
			return &no{"offline", "Tailscale can't be reached: " + st.BackendState}
		case <-time.After(50 * time.Millisecond):
		}
	}
}

// dial connects to a device in this Tailscale, and never to anywhere else: a sign-in for a name that's
// only by chance the same on the internet must not go there.
func (h *helper) dial(ctx context.Context, host, port string) (net.Conn, *no) {
	if _, err := strconv.ParseUint(port, 10, 16); err != nil {
		return nil, &no{"failed", "that's not a port"}
	}
	if no := h.up(ctx); no != nil {
		return nil, no
	}
	host = strings.Trim(host, "[]")
	ips := []netip.Addr{}
	if ip, err := netip.ParseAddr(host); err == nil {
		ips = append(ips, ip)
	} else if ips, err = h.ts.LookupIP(ctx, "ip", host); err != nil {
		return nil, &no{"unknown", err.Error()}
	}
	st, err := h.lc.Status(ctx)
	if err != nil {
		return nil, &no{"failed", err.Error()}
	}
	said := &no{"unknown", "that isn't in this Tailscale"}
	for _, ip := range ips {
		if !within(st, ip.Unmap()) {
			continue
		}
		c, err := h.ts.Dial(ctx, "tcp", net.JoinHostPort(ip.String(), port))
		if err == nil {
			return c, nil
		}
		said = &no{"away", err.Error()}
		if strings.Contains(err.Error(), "refused") {
			said.word = "refused"
		}
	}
	return nil, said
}

// within: is it a device of this Tailscale, or behind one that passes it on? (Not by way of an exit node:
// that's the internet.)
func within(st *ipnstate.Status, ip netip.Addr) bool {
	for _, p := range st.Peer {
		if p.AllowedIPs == nil {
			continue
		}
		for _, r := range p.AllowedIPs.All() {
			if r.Bits() > 0 && r.Contains(ip) {
				return true
			}
		}
	}
	return false
}

type status struct {
	Protocol int    `json:"protocol"`
	State    string `json:"state"` // "connected", or a word of `no`
	Page     string `json:"page,omitempty"`
	Device   string `json:"device,omitempty"`
	Person   string `json:"person,omitempty"`
	Tailnet  string `json:"tailnet,omitempty"`
	Expires  string `json:"expires,omitempty"`
}

func (h *helper) status(ctx context.Context, c net.Conn) {
	s := status{Protocol: protocol, State: "connected"}
	if no := h.up(ctx); no != nil {
		s.State = no.word
	}
	if h.lc != nil {
		if st, err := h.lc.StatusWithoutPeers(ctx); err == nil {
			s.Page = st.AuthURL
			if me := st.Self; me != nil && s.State == "connected" {
				s.Device = strings.TrimSuffix(me.DNSName, ".")
				s.Person = st.User[me.UserID].LoginName
				if me.KeyExpiry != nil {
					s.Expires = me.KeyExpiry.UTC().Format(time.RFC3339)
				}
			}
			if st.CurrentTailnet != nil {
				s.Tailnet = st.CurrentTailnet.Name
			}
		}
	}
	json.NewEncoder(c).Encode(s)
}

// join passes everything on, both ways, until both are done.
func join(c *net.UnixConn, in *bufio.Reader, to net.Conn) {
	done := make(chan struct{})
	go func() {
		// (what came along with the first line is in `in`)
		if n := in.Buffered(); n > 0 {
			b, _ := in.Peek(n)
			to.Write(b)
		}
		pass(to, c)
		if w, ok := to.(interface{ CloseWrite() error }); ok {
			w.CloseWrite()
		} else {
			to.Close()
		}
		close(done)
	}()
	pass(c, to)
	c.CloseWrite()
	// (the server is done. Whoever still talks to it gets a moment, and no more)
	select {
	case <-done:
	case <-time.After(30 * time.Second):
	}
}

var pieces = sync.Pool{New: func() any { b := make([]byte, 64<<10); return &b }}

func pass(to io.Writer, from io.Reader) {
	b := pieces.Get().(*[]byte)
	defer pieces.Put(b)
	// (without the shortcuts of io.Copy, which take a buffer of their own each time)
	io.CopyBuffer(struct{ io.Writer }{to}, struct{ io.Reader }{from}, *b)
}
