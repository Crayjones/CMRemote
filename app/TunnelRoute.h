#pragma once
#include "VncSocket.h"
#include <QByteArray>
#include <functional>

// The way to a server: the private SOCKS5 proxy of an SSH tunnel (core/src/ssh_tunnel.rs), or
// port 0 for a direct connection.
struct TunnelRoute {
    quint16 port = 0;
    QByteArray secret;
    bool direct() const { return port == 0; }
};
// Connects to host and port from the far end of the tunnel, for RDP and VNC. Never tries a
// direct connection. The socket is returned non-blocking, with TCP_NODELAY.
VncSocketHandle connectTunnel(const TunnelRoute& route, const QString& host, quint16 port, int timeoutMs, VncWake& wake,
                              const std::function<bool()>& cancelled, QString& error);
