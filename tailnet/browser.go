package main

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"net"
	"net/netip"
	"os"
	"strconv"
	"strings"
	"syscall"

	"tailscale.com/net/socks5"
)

// browser opens an entrance for a browser window of its own (the apps start it with a passing profile):
// browsers can't come in through the socket file. It's there for as long as whoever asked stays
// connected, only this person's programs get in, and it leads to devices of this Tailscale only.
func (h *helper) browser(ctx context.Context, c *net.UnixConn, in *bufio.Reader) {
	if no := h.up(ctx); no != nil {
		no.tell(c)
		return
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		(&no{"failed", err.Error()}).tell(c)
		return
	}
	defer ln.Close()
	way := &socks5.Server{
		Logf: func(string, ...any) {},
		Dialer: func(ctx context.Context, network, addr string) (net.Conn, error) {
			host, port, err := net.SplitHostPort(addr)
			if err != nil || !strings.HasPrefix(network, "tcp") {
				return nil, syscall.EHOSTUNREACH
			}
			ctx, cancel := context.WithTimeout(ctx, patience)
			defer cancel()
			to, no := h.dial(ctx, host, port)
			if no != nil {
				return nil, fmt.Errorf("%s: %s", no.word, no.words)
			}
			return to, nil
		},
	}
	go way.Serve(&mine{ln})
	fmt.Fprintf(c, "OK %d\n", ln.Addr().(*net.TCPAddr).Port)
	// (until the app hangs up, or is gone)
	io.Copy(io.Discard, in)
}

// mine lets in only what this person's programs open.
type mine struct{ net.Listener }

func (m *mine) Accept() (net.Conn, error) {
	for {
		c, err := m.Listener.Accept()
		if err != nil {
			return nil, err
		}
		if from, ok := c.RemoteAddr().(*net.TCPAddr); ok && whose(from.AddrPort()) == os.Getuid() {
			return c, nil
		}
		c.Close()
	}
}

// whose finds out who has the other end of a connection on this computer, or -1.
func whose(from netip.AddrPort) int {
	f, err := os.Open("/proc/net/tcp")
	if err != nil {
		return -1
	}
	defer f.Close()
	a := from.Addr().Unmap().As4()
	// (the kernel writes the address as a number in the computer's own byte order)
	want := []string{
		fmt.Sprintf("%02X%02X%02X%02X:%04X", a[3], a[2], a[1], a[0], from.Port()),
		fmt.Sprintf("%02X%02X%02X%02X:%04X", a[0], a[1], a[2], a[3], from.Port()),
	}
	rows := bufio.NewScanner(f)
	for rows.Scan() {
		r := strings.Fields(rows.Text())
		if len(r) > 7 && (r[1] == want[0] || r[1] == want[1]) {
			if uid, err := strconv.Atoi(r[7]); err == nil {
				return uid
			}
		}
	}
	return -1
}
