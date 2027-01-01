#include "TunnelRoute.h"
#include <QElapsedTimer>
#ifdef _WIN32
#include <winsock2.h>
#else
#include <cerrno>
#include <sys/socket.h>
#endif

namespace {
qsizetype receive(VncSocketHandle socket, char* data, qsizetype size) {
#ifdef _WIN32
    return ::recv(SOCKET(socket), data, int(size), 0);
#else
    return ::recv(socket, data, size_t(size), 0);
#endif
}
qsizetype transmit(VncSocketHandle socket, const QByteArray& bytes) {
#ifdef _WIN32
    return ::send(SOCKET(socket), bytes.constData(), int(bytes.size()), 0);
#elif defined(MSG_NOSIGNAL)
    return ::send(socket, bytes.constData(), size_t(bytes.size()), MSG_NOSIGNAL);
#else
    return ::send(socket, bytes.constData(), size_t(bytes.size()), 0);
#endif
}
bool wouldBlock() {
#ifdef _WIN32
    return WSAGetLastError() == WSAEWOULDBLOCK;
#else
    return errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR;
#endif
}
}

VncSocketHandle connectTunnel(const TunnelRoute& route, const QString& host, quint16 port, int timeoutMs, VncWake& wake,
                              const std::function<bool()>& cancelled, QString& error) {
    error = "The server could not be reached through the SSH tunnel.";
    const auto name = host.toUtf8();
    if (route.direct() || name.isEmpty() || name.size() > 255 || route.secret.size() > 255) return invalidVncSocket();
    const std::atomic<bool> proceed{false};
    const auto socket = connectVncSocket({"127.0.0.1"}, route.port, timeoutMs, wake, proceed);
    if (socket == invalidVncSocket()) return socket;
    QElapsedTimer elapsed; elapsed.start();
    // One request, then its complete answer. The messages are far smaller than a socket buffer.
    const auto exchange = [&](const QByteArray& request, qsizetype size) {
        QByteArray answer; if (transmit(socket, request) != request.size()) return answer;
        while (answer.size() < size && !cancelled() && elapsed.elapsed() < timeoutMs) {
            if (waitVncSocket(socket, wake, 50) == VncWait::Error) break;
            char buffer[16]; const auto length = receive(socket, buffer, size - answer.size());
            if (length > 0) answer.append(buffer, length); else if (length == 0 || !wouldBlock()) break;
        }
        return answer;
    };
    const auto counted = [](const QByteArray& text) { return char(text.size()) + text; };
    const QByteArray user("cmremote");
    if (exchange(QByteArray("\x05\x01\x02", 3), 2) == QByteArray("\x05\x02", 2) &&
        exchange('\x01' + counted(user) + counted(route.secret), 2) == QByteArray("\x01\x00", 2)) {
        const auto answer = exchange(QByteArray("\x05\x01\x00\x03", 4) + counted(name) + char(port >> 8) + char(port & 0xff), 10);
        if (answer.size() == 10 && answer.at(1) == 0) { error.clear(); return socket; }
        if (answer.size() == 10 && answer.at(1) == 2) error = "The SSH tunnel's server does not allow connections to this address.";
    }
    closeVncSocket(socket); return invalidVncSocket();
}
