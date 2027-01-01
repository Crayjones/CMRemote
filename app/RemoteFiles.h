#pragma once
#include <QList>
#include <QMetaType>
#include <QString>

// Files on an SFTP or FTP server, as the core reports them (see FileRequest and FileEvent in
// core/src/ssh.rs).
struct RemoteFile {
    static constexpr quint32 UnknownMode = 0xffffffff;
    QString name;
    bool folder = false; // also for a link to a folder
    bool link = false, special = false;
    quint64 size = 0;
    qint64 modified = -1; // Unix time, or -1
    quint32 mode = UnknownMode;
};
struct RemoteFileRequest {
    enum class Action { List, MakeFolder, Rename, Delete, SetMode, Download, Upload } action = Action::List;
    QString path, target; // the path is on the server, except for Upload, where the target is
    bool folder = false, replace = false;
    quint32 mode = 0;
    quint64 size = 0;
    qint64 modified = -1;
};
struct RemoteFileEvent {
    enum class State { Listed, Progress, Done, Failed, Canceled } state = State::Done;
    quint64 id = 0;
    QString path;
    QList<RemoteFile> entries;
    quint64 done = 0, total = 0;
    QString text;
};
Q_DECLARE_METATYPE(RemoteFileEvent)
