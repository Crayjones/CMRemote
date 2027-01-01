#pragma once
#include "RdpTarget.h"
#include <QComboBox>
#include <QRegularExpression>
#include <QToolBar>
#include <QWidget>

inline void sizeQuickConnect(QWidget* controls, QComboBox* address, QToolBar* toolbar) {
    controls->setMinimumWidth(0);
    controls->setMaximumWidth(480);
    controls->setSizePolicy(QSizePolicy::Maximum, QSizePolicy::Fixed);
    address->setMinimumWidth(180);
    address->setMaximumWidth(320);
    address->setSizePolicy(QSizePolicy::Preferred, QSizePolicy::Fixed);
    toolbar->setMaximumWidth(500);
    toolbar->setSizePolicy(QSizePolicy::Maximum, QSizePolicy::Fixed);
}

// A port name of the kind this system uses.
inline QString exampleSerialPort() {
#if defined(Q_OS_WIN)
    return "COM3";
#elif defined(Q_OS_MACOS)
    return "/dev/cu.usbserial-0001";
#else
    return "/dev/ttyUSB0";
#endif
}
// "host:3389" typed for RDP becomes "host:22" when SSH is chosen. Other ports stay.
inline QString followDefaultPort(const QString& endpoint, const QString& from, const QString& to) {
    static const QRegularExpression pattern(R"(^(\[[^\]]+\]|[^:\[\]]+):(\d+)$)");
    const auto match = pattern.match(endpoint.trimmed());
    const auto port = match.captured(2).toInt();
    if (to == "serial" || !match.hasMatch() || (port != protocolDefaultPort(from) && port != protocolDefaultPort(from, true, true))) return endpoint;
    return match.captured(1) + ":" + QString::number(protocolDefaultPort(to));
}
