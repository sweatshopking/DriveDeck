package main

import (
	"bufio"
	"context"
	"net"
)

func (h *helper) browser(ctx context.Context, c *net.UnixConn, in *bufio.Reader, host, port string) {
	(&no{"unknown", "not yet"}).tell(c)
}
