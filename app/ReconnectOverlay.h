#pragma once
#include <QWidget>
class QLabel;

// Grays out a disconnected fullscreen session and offers to reconnect it there.
class ReconnectOverlay final : public QWidget {
    Q_OBJECT
public:
    // Covers the session and follows its size.
    explicit ReconnectOverlay(QWidget* session);
    void setReason(QString reason);
signals:
    void reconnectRequested();
protected:
    void paintEvent(QPaintEvent* event) override;
    bool eventFilter(QObject* watched, QEvent* event) override;
private:
    QLabel* reason_;
};
