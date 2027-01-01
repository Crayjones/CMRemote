#include "FileBrowser.h"
#include "ModernTheme.h"
#include <QAbstractTableModel>
#include <QAction>
#include <QApplication>
#include <QCheckBox>
#include <QClipboard>
#include <QDateTime>
#include <QDialogButtonBox>
#include <QDir>
#include <QDropEvent>
#include <QFileDialog>
#include <QFileInfo>
#include <QGridLayout>
#include <QHeaderView>
#include <QInputDialog>
#include <QLabel>
#include <QLineEdit>
#include <QLocale>
#include <QMenu>
#include <QMessageBox>
#include <QMimeData>
#include <QPushButton>
#include <QRegularExpression>
#include <QRegularExpressionValidator>
#include <QScrollBar>
#include <QSplitter>
#include <QTimer>
#include <QToolBar>
#include <QToolButton>
#include <QTreeView>
#include <QTreeWidget>
#include <QUrl>
#include <QVBoxLayout>
#include <algorithm>

namespace {
QString joined(const QString& folder, const QString& name) { return folder.endsWith('/') ? folder + name : folder + "/" + name; }
QString parentOf(const QString& path) { const auto end = path.lastIndexOf('/'); return end <= 0 ? QString("/") : path.left(end); }
QString nameOf(const QString& path) { return path.section('/', -1); }
// Server names can hold line breaks, and characters that make a name read as another one.
QString plain(QString name) {
    for (auto& ch : name) if (ch.category() == QChar::Other_Control || ch.category() == QChar::Other_Format || ch.category() == QChar::Separator_Line || ch.category() == QChar::Separator_Paragraph) ch = QChar(0xfffd);
    return name;
}
QString permissions(quint32 mode) {
    if (mode == RemoteFile::UnknownMode) return {};
    QString text; for (int bit = 8; bit >= 0; --bit) text += mode >> bit & 1 ? QChar("xwr"[bit % 3]) : QChar('-');
    return text;
}
QString amount(quint64 bytes) { return QLocale().formattedDataSize(qint64(bytes)); }
QString counted(qsizetype count, const char* one, const char* many) { return QString::number(count) + " " + (count == 1 ? one : many); }
QString listed(const QStringList& names) {
    QStringList shown; for (const auto& name : names.mid(0, 8)) shown << plain(name);
    if (names.size() > shown.size()) shown << QString("… and %1 more").arg(names.size() - shown.size());
    return shown.join('\n');
}
}

class RemoteFileModel final : public QAbstractTableModel {
    Q_OBJECT
public:
    enum Column { Name, Size, Modified, Permissions, Columns };
    using QAbstractTableModel::QAbstractTableModel;
    int rowCount(const QModelIndex& parent = {}) const override { return parent.isValid() ? 0 : int(files_.size()); }
    int columnCount(const QModelIndex& = {}) const override { return Columns; }
    const RemoteFile& file(int row) const { return files_.at(row); }
    int row(const QString& name) const { for (int i = 0; i < files_.size(); ++i) if (files_.at(i).name == name) return i; return -1; }
    const QList<RemoteFile>& files() const { return files_; }
    void setFiles(QList<RemoteFile> files) { beginResetModel(); files_ = std::move(files); arrange(); endResetModel(); }
    void sort(int column, Qt::SortOrder order) override {
        column_ = column; order_ = order; emit layoutAboutToBeChanged();
        const auto before = persistentIndexList(); QStringList names; for (const auto& index : before) names << files_.at(index.row()).name;
        arrange(); QModelIndexList after; for (qsizetype i = 0; i < before.size(); ++i) after << index(row(names.at(i)), before.at(i).column());
        changePersistentIndexList(before, after); emit layoutChanged();
    }
    QVariant headerData(int section, Qt::Orientation orientation, int role) const override {
        if (orientation == Qt::Horizontal && role == Qt::DisplayRole) return QStringList{"Name", "Size", "Modified", "Permissions"}.value(section);
        if (orientation == Qt::Horizontal && role == Qt::TextAlignmentRole && section == Size) return int(Qt::AlignRight | Qt::AlignVCenter);
        return {};
    }
    QVariant data(const QModelIndex& index, int role) const override {
        if (!index.isValid()) return {}; const auto& file = files_.at(index.row());
        if (role == Qt::EditRole && index.column() == Name) return file.name;
        if (role == Qt::DecorationRole && index.column() == Name) return ModernTheme::icon(file.folder ? "folder" : "file");
        if (role == Qt::TextAlignmentRole && index.column() == Size) return int(Qt::AlignRight | Qt::AlignVCenter);
        if (role == Qt::ToolTipRole && index.column() == Name) return QString("<qt>" + plain(file.name).toHtmlEscaped() + (file.link ? "<br>Link" : file.special ? "<br>Not a file: a device, pipe or socket" : "") + "</qt>");
        if (role != Qt::DisplayRole) return {};
        switch (index.column()) {
        case Name: return plain(file.name) + (file.link ? QString::fromUtf8(" ↗") : QString());
        case Size: return file.folder ? QString() : amount(file.size);
        case Modified: return file.modified < 0 ? QString() : QLocale().toString(QDateTime::fromSecsSinceEpoch(file.modified), QLocale::ShortFormat);
        case Permissions: return permissions(file.mode);
        }
        return {};
    }
    Qt::ItemFlags flags(const QModelIndex& index) const override {
        if (!index.isValid()) return Qt::ItemIsDropEnabled;
        auto flags = Qt::ItemIsEnabled | Qt::ItemIsSelectable | Qt::ItemNeverHasChildren; if (index.column() == Name) flags |= Qt::ItemIsEditable;
        return files_.at(index.row()).folder ? flags | Qt::ItemIsDropEnabled : flags;
    }
    // The name changes when the server has changed it.
    bool setData(const QModelIndex& index, const QVariant& value, int role) override {
        if (role == Qt::EditRole && index.isValid()) emit renamed(files_.at(index.row()), value.toString());
        return false;
    }
    Qt::DropActions supportedDropActions() const override { return Qt::CopyAction; }
    QStringList mimeTypes() const override { return {"text/uri-list"}; }
    bool canDropMimeData(const QMimeData* data, Qt::DropAction, int, int, const QModelIndex&) const override { const auto urls = data->urls(); return std::any_of(urls.begin(), urls.end(), [](const QUrl& url) { return url.isLocalFile(); }); }
    bool dropMimeData(const QMimeData* data, Qt::DropAction, int, int, const QModelIndex& parent) override {
        QStringList paths; for (const auto& url : data->urls()) if (url.isLocalFile()) paths << url.toLocalFile();
        if (paths.isEmpty()) return false;
        emit dropped(paths, parent.isValid() && files_.at(parent.row()).folder ? files_.at(parent.row()).name : QString()); return true;
    }
signals:
    void renamed(RemoteFile file, QString name);
    void dropped(QStringList paths, QString folder);
private:
    void arrange() {
        const auto less = [this](const RemoteFile& a, const RemoteFile& b) {
            // Folders stay on top, whichever way the list is sorted.
            if (a.folder != b.folder) return a.folder;
            int order = 0;
            if (column_ == Size && a.size != b.size) order = a.size < b.size ? -1 : 1;
            else if (column_ == Modified && a.modified != b.modified) order = a.modified < b.modified ? -1 : 1;
            else if (column_ == Permissions && a.mode != b.mode) order = a.mode < b.mode ? -1 : 1;
            if (!order) { const int name = QString::localeAwareCompare(a.name.toLower(), b.name.toLower()); order = name ? name : a.name.compare(b.name); if (column_ != Name) return order < 0; }
            return order_ == Qt::AscendingOrder ? order < 0 : order > 0;
        };
        std::stable_sort(files_.begin(), files_.end(), less);
    }
    QList<RemoteFile> files_;
    int column_ = Name;
    Qt::SortOrder order_ = Qt::AscendingOrder;
};

FileBrowser::FileBrowser(QWidget* parent) : QWidget(parent) {
    setObjectName("fileBrowser"); auto* layout = new QVBoxLayout(this); layout->setContentsMargins(0, 0, 0, 0); layout->setSpacing(0);
    const auto action = [this](const char* name, const QString& text, const QString& icon, auto run, QKeySequence keys = {}) {
        auto* action = new QAction(icon.isEmpty() ? QIcon() : ModernTheme::icon(icon), text, this); action->setObjectName(name);
        if (!keys.isEmpty()) { action->setShortcut(keys); action->setShortcutContext(Qt::WidgetWithChildrenShortcut); action->setToolTip(text + " (" + keys.toString(QKeySequence::NativeText) + ")"); }
        connect(action, &QAction::triggered, this, run); return action;
    };
    up_ = action("filesUp", "Parent folder", "arrow-up", [this] { goUp(); }, QKeySequence(Qt::ALT | Qt::Key_Up));
    homeAction_ = action("filesHome", "Start folder", "home", [this] { open(home_); });
    refresh_ = action("filesRefresh", "Refresh", "refresh", [this] { refresh(); }, QKeySequence(Qt::Key_F5));
    newFolder_ = action("filesNewFolder", "New folder…", "folder-plus", [this] { makeFolder(); });
    upload_ = action("filesUpload", "Upload files…", "upload", [this] { chooseUpload(false); });
    uploadFolder_ = action("filesUploadFolder", "Upload folder…", "folder-open", [this] { chooseUpload(true); });
    download_ = action("filesDownload", "Download…", "download", [this] { chooseDownload(); });
    delete_ = action("filesDelete", "Delete…", "trash", [this] { remove(); }, QKeySequence(Qt::Key_Delete));
    rename_ = action("filesRename", "Rename", "pencil", [this] { view_->edit(view_->currentIndex().siblingAtColumn(RemoteFileModel::Name)); }, QKeySequence(Qt::Key_F2));
    mode_ = action("filesPermissions", "Permissions…", "", [this] { changeMode(); });
    copyPath_ = action("filesCopyPath", "Copy path", "copy", [this] { QStringList paths; for (const auto& file : selected()) paths << joined(path_, file.name); QApplication::clipboard()->setText(paths.isEmpty() ? path_ : paths.join('\n')); });
    open_ = action("filesOpen", "Open", "", [this] { activate(view_->currentIndex()); });
    cancel_ = action("filesCancel", "Cancel", "x", [this] { cancelTransfers(false); });
    clear_ = action("filesClear", "Clear finished", "", [this] {
        for (int i = list_->topLevelItemCount() - 1; i >= 0; --i) if (!list_->topLevelItem(i)->data(0, Qt::UserRole).toULongLong()) delete list_->takeTopLevelItem(i);
        updateActions();
    });

    auto* bar = new QToolBar(this); bar->setObjectName("filesToolbar"); bar->setIconSize({16, 16}); bar->setToolButtonStyle(Qt::ToolButtonIconOnly);
    address_ = new QLineEdit(bar); address_->setObjectName("filesPath"); address_->setAccessibleName("Folder on the server"); address_->setPlaceholderText("Folder on the server");
    connect(address_, &QLineEdit::returnPressed, this, [this] { open(address_->text()); view_->setFocus(); });
    bar->addActions({up_, homeAction_, refresh_}); bar->addWidget(address_); bar->addActions({newFolder_, upload_, uploadFolder_, download_, delete_}); layout->addWidget(bar);
    message_ = new QLabel(this); message_->setObjectName("filesMessage"); message_->setTextFormat(Qt::PlainText); message_->setWordWrap(true); message_->setTextInteractionFlags(Qt::TextSelectableByMouse);
    message_->setContentsMargins(8, 4, 8, 4); message_->hide(); layout->addWidget(message_);

    auto* splitter = new QSplitter(Qt::Vertical, this); splitter->setChildrenCollapsible(false); layout->addWidget(splitter, 1);
    model_ = new RemoteFileModel(this); view_ = new QTreeView(splitter); view_->setObjectName("filesView"); view_->setModel(model_); view_->setAccessibleName("Files on the server");
    view_->setRootIsDecorated(false); view_->setItemsExpandable(false); view_->setUniformRowHeights(true); view_->setAllColumnsShowFocus(true); view_->setAlternatingRowColors(true);
    view_->setSelectionMode(QAbstractItemView::ExtendedSelection); view_->setEditTriggers(QAbstractItemView::NoEditTriggers); view_->setContextMenuPolicy(Qt::CustomContextMenu);
    view_->setAcceptDrops(true); view_->setDragDropMode(QAbstractItemView::DropOnly); view_->setDropIndicatorShown(true);
    view_->setSortingEnabled(true); view_->sortByColumn(RemoteFileModel::Name, Qt::AscendingOrder);
    view_->header()->setStretchLastSection(false); view_->header()->setSectionResizeMode(RemoteFileModel::Name, QHeaderView::Stretch);
    view_->header()->resizeSection(RemoteFileModel::Size, 100); view_->header()->resizeSection(RemoteFileModel::Modified, 150); view_->header()->resizeSection(RemoteFileModel::Permissions, 110);
    view_->addActions({rename_, delete_}); addActions({up_, refresh_});
    connect(view_, &QTreeView::activated, this, &FileBrowser::activate);
    connect(view_, &QTreeView::customContextMenuRequested, this, &FileBrowser::showContextMenu);
    connect(view_->selectionModel(), &QItemSelectionModel::selectionChanged, this, [this] { updateActions(); updateSummary(); });
    connect(model_, &RemoteFileModel::renamed, this, &FileBrowser::rename);
    connect(model_, &RemoteFileModel::dropped, this, [this](const QStringList& paths, const QString& folder) { upload(paths, folder.isEmpty() ? QString() : joined(path_, folder)); }, Qt::QueuedConnection);

    transferPanel_ = new QWidget(splitter); auto* below = new QVBoxLayout(transferPanel_); below->setContentsMargins(0, 0, 0, 0); below->setSpacing(0);
    list_ = new QTreeWidget(transferPanel_); list_->setObjectName("filesTransfers"); list_->setAccessibleName("Transfers"); list_->setRootIsDecorated(false); list_->setUniformRowHeights(true);
    list_->setSelectionMode(QAbstractItemView::ExtendedSelection); list_->setHeaderLabels({"Transfer", "Folder", "Status"}); list_->setContextMenuPolicy(Qt::ActionsContextMenu);
    list_->header()->setStretchLastSection(true); list_->header()->resizeSection(0, 240); list_->header()->resizeSection(1, 220); list_->addActions({cancel_, clear_});
    connect(list_, &QTreeWidget::itemSelectionChanged, this, &FileBrowser::updateActions);
    auto* controls = new QToolBar(transferPanel_); controls->setIconSize({16, 16}); controls->setToolButtonStyle(Qt::ToolButtonTextBesideIcon); controls->addActions({cancel_, clear_});
    below->addWidget(list_, 1); below->addWidget(controls); transferPanel_->hide();
    splitter->setStretchFactor(0, 3); splitter->setStretchFactor(1, 1);
    summary_ = new QLabel(this); summary_->setObjectName("filesSummary"); summary_->setContentsMargins(8, 3, 8, 3); layout->addWidget(summary_);
    setFocusProxy(view_);
    // Several uploads that end together need one new listing.
    reload_ = new QTimer(this); reload_->setSingleShot(true); reload_->setInterval(250);
    connect(reload_, &QTimer::timeout, this, [this] {
        // Not while another folder opens, which this would undo, nor under a name that is being edited.
        if (listing_ || view_->findChild<QLineEdit*>()) reload_->start(); else refresh();
    });
    updateActions();
}
void FileBrowser::setBackend(Backend backend) {
    if (dialog_) dialog_->reject();
    backend_ = std::move(backend); listing_ = 0; operations_.clear(); reload_->stop();
    for (const auto id : transfers_.keys()) endTransfer(id, "The connection ended", true);
    // The list stays, to read. Nothing in it can be used until there is a connection again.
    if (backend_.request) open({}); else say({});
    updateActions();
}

// Folders -------------------------------------------------------------------------------------

void FileBrowser::open(const QString& path) {
    if (!backend_.request) return;
    wanted_ = path; listing_ = backend_.request({RemoteFileRequest::Action::List, path}); if (!listing_) return;
    const auto id = listing_; QTimer::singleShot(400, this, [this, id] { if (listing_ == id) say("Loading…"); });
}
void FileBrowser::refresh() {
    if (path_.isEmpty()) { open({}); return; }
    if (select_.isEmpty() && view_->currentIndex().isValid()) select_ = model_->file(view_->currentIndex().row()).name;
    open(path_);
}
void FileBrowser::goUp() { if (path_.isEmpty() || path_ == "/") return; select_ = nameOf(path_); open(parentOf(path_)); }
void FileBrowser::activate(const QModelIndex& index) {
    if (!index.isValid() || !backend_.request) return;
    const auto file = model_->file(index.row()); if (file.folder) open(joined(path_, file.name)); else if (!file.special) chooseDownload();
}
void FileBrowser::fileEvent(const RemoteFileEvent& event) {
    using State = RemoteFileEvent::State;
    if (const auto found = transfers_.find(event.id); found != transfers_.end()) {
        if (event.state == State::Progress) {
            const auto elapsed = std::max<qint64>(1, QDateTime::currentMSecsSinceEpoch() - (found->started ? found->started : found->started = QDateTime::currentMSecsSinceEpoch()));
            auto text = event.total ? QString("%1% — %2 of %3").arg(event.done * 100 / event.total).arg(amount(event.done), amount(event.total)) : amount(event.done);
            if (elapsed > 1000 && event.done) text += ", " + amount(event.done * 1000 / quint64(elapsed)) + "/s";
            if (const auto name = nameOf(event.path); !name.isEmpty() && name != found->name) text += " — " + plain(name);
            found->item->setText(2, text); return;
        }
        const auto transfer = *found;
        if (event.state == State::Done) endTransfer(event.id, "Finished" + (event.done ? ", " + amount(event.done) : QString()) + (event.text.isEmpty() ? QString() : ". " + event.text), !event.text.isEmpty());
        else if (event.state == State::Canceled) endTransfer(event.id, "Canceled", false);
        else {
            endTransfer(event.id, event.text, true);
            emit failed(plain(transfer.name) + " could not be " + (transfer.upload ? "uploaded: " : "downloaded: ") + event.text);
        }
        if (transfer.upload) changed(transfer.folder);
        return;
    }
    if (event.id == listing_ && listing_) {
        if (event.state != State::Listed) {
            listing_ = 0; select_.clear(); address_->setText(path_); say(event.text.isEmpty() ? QString("The folder could not be opened.") : event.text, true); return;
        }
        // The same folder again keeps the selection and the position.
        const bool again = event.path == path_; QStringList names; if (again) for (const auto& file : selected()) names << file.name;
        const int position = view_->verticalScrollBar()->value(); listing_ = 0; path_ = event.path; if (home_.isEmpty()) home_ = path_;
        address_->setText(path_); if (!message_->property("error").toBool() || !again) say({});
        model_->setFiles(event.entries); const auto wanted = std::exchange(select_, {});
        for (const auto& name : names) if (const int row = model_->row(name); row >= 0) view_->selectionModel()->select(model_->index(row, 0), QItemSelectionModel::Select | QItemSelectionModel::Rows);
        if (const int row = model_->row(wanted); row >= 0) {
            view_->selectionModel()->setCurrentIndex(model_->index(row, 0), names.isEmpty() ? QItemSelectionModel::ClearAndSelect | QItemSelectionModel::Rows : QItemSelectionModel::NoUpdate);
            if (!again || !names.contains(wanted)) view_->scrollTo(model_->index(row, 0));
        } else if (!again && model_->rowCount()) view_->selectionModel()->setCurrentIndex(model_->index(0, 0), QItemSelectionModel::NoUpdate);
        if (again) view_->verticalScrollBar()->setValue(position); updateActions(); updateSummary(); return;
    }
    const auto found = operations_.find(event.id); if (found == operations_.end()) return;
    if (event.state == State::Progress) { if (found->deletes) say("Deleting… " + counted(qsizetype(event.done), "item", "items")); return; }
    const auto operation = *found; operations_.erase(found);
    if (event.state == State::Failed) { say(event.text, true); emit failed(event.text); } else { say({}); if (!operation.select.isEmpty()) select_ = operation.select; }
    changed(path_);
}
void FileBrowser::changed(const QString& folder) { if (backend_.request && (folder == path_ || folder.startsWith(joined(path_, {})))) reload_->start(); }
void FileBrowser::say(const QString& text, bool error) { message_->setProperty("error", error); message_->setText(text); message_->setVisible(!text.isEmpty()); }
QList<RemoteFile> FileBrowser::selected() const {
    QList<RemoteFile> files; auto rows = view_->selectionModel()->selectedRows(); std::sort(rows.begin(), rows.end());
    for (const auto& index : rows) files << model_->file(index.row());
    return files;
}
void FileBrowser::updateActions() {
    const auto files = selected(); const bool ready = bool(backend_.request), some = ready && !files.isEmpty();
    for (auto* action : {homeAction_, refresh_, newFolder_, upload_, uploadFolder_}) action->setEnabled(ready && !path_.isEmpty());
    up_->setEnabled(ready && path_ != "/" && !path_.isEmpty()); address_->setEnabled(ready); refresh_->setEnabled(ready); view_->setEnabled(ready);
    download_->setEnabled(some && std::none_of(files.begin(), files.end(), [](const RemoteFile& file) { return file.special; })); delete_->setEnabled(some); rename_->setEnabled(ready && files.size() == 1);
    mode_->setEnabled(some && std::all_of(files.begin(), files.end(), [](const RemoteFile& file) { return file.mode != RemoteFile::UnknownMode; })); copyPath_->setEnabled(!path_.isEmpty()); open_->setEnabled(ready && files.size() == 1 && files.front().folder);
    const auto chosen = list_->selectedItems(); cancel_->setEnabled(!transfers_.isEmpty()); cancel_->setText(std::any_of(chosen.begin(), chosen.end(), [](const auto* item) { return item->data(0, Qt::UserRole).toULongLong(); }) ? "Cancel selected" : "Cancel all");
    clear_->setEnabled(list_->topLevelItemCount() > transfers_.size()); transferPanel_->setVisible(list_->topLevelItemCount() > 0);
}
void FileBrowser::updateSummary() {
    const auto files = selected(); quint64 size = 0; for (const auto& file : files.isEmpty() ? model_->files() : files) if (!file.folder) size += file.size;
    summary_->setText((files.isEmpty() ? QString() : QString::number(files.size()) + " of ") + counted(model_->rowCount(), "item", "items") + (files.isEmpty() ? "" : " selected") + (size ? ", " + amount(size) : QString()));
}
void FileBrowser::showContextMenu(const QPoint& position) {
    if (!backend_.request) return;
    if (!view_->indexAt(position).isValid()) view_->clearSelection();
    auto* menu = new QMenu(this); menu->setObjectName("filesMenu"); menu->setAttribute(Qt::WA_DeleteOnClose);
    if (selected().isEmpty()) { menu->addActions({upload_, uploadFolder_, newFolder_}); menu->addSeparator(); menu->addActions({refresh_, copyPath_}); }
    else { menu->addActions({open_, download_}); menu->addSeparator(); menu->addActions({rename_, delete_, mode_, copyPath_}); }
    menu->popup(view_->viewport()->mapToGlobal(position));
}

// Changes -------------------------------------------------------------------------------------

// Only one question at a time. It must not block, because the session goes on behind it.
void FileBrowser::present(QDialog* dialog, const QString& name) {
    if (dialog_) dialog_->reject();
    dialog_ = dialog; dialog->setObjectName(name); dialog->setAttribute(Qt::WA_DeleteOnClose);
    if (auto* picker = qobject_cast<QFileDialog*>(dialog); picker && !nativeDialogs_) picker->setOption(QFileDialog::DontUseNativeDialog);
    dialog->open();
}
void FileBrowser::operate(const RemoteFileRequest& request, Operation operation) {
    if (!backend_.request) return;
    if (const auto id = backend_.request(request)) operations_.insert(id, std::move(operation));
}
bool FileBrowser::validName(const QString& name) {
    if (!name.isEmpty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\n') && !name.contains('\r') && !name.contains(QChar(0))) return true;
    say("A name cannot be empty, \".\" or \"..\", or contain a slash.", true); return false;
}
void FileBrowser::makeFolder() {
    auto* dialog = new QInputDialog(this); dialog->setWindowTitle("New Folder"); dialog->setLabelText("Folder name:");
    connect(dialog, &QInputDialog::textValueSelected, this, [this, folder = path_](const QString& name) {
        if (validName(name)) operate({RemoteFileRequest::Action::MakeFolder, joined(folder, name)}, {folder == path_ ? name : QString()});
    });
    present(dialog, "filesNewFolderDialog");
}
void FileBrowser::rename(const RemoteFile& file, const QString& name) {
    if (name == file.name || !validName(name)) return;
    operate({RemoteFileRequest::Action::Rename, joined(path_, file.name), joined(path_, name)}, {name});
}
void FileBrowser::remove() {
    const auto files = selected(); if (files.isEmpty()) return;
    QStringList names; bool folders = false; for (const auto& file : files) { names << file.name; folders = folders || (file.folder && !file.link); }
    auto* question = new QMessageBox(QMessageBox::Warning, "Delete from Server", files.size() == 1 ? "Delete \"" + plain(files.front().name) + "\" from the server?" : "Delete " + counted(files.size(), "item", "items") + " from the server?\n\n" + listed(names), QMessageBox::Cancel, this);
    question->setTextFormat(Qt::PlainText); question->setInformativeText(QString(folders ? "Folders are deleted with everything in them. " : "") + "This cannot be undone."); question->setDefaultButton(QMessageBox::Cancel);
    auto* confirm = question->addButton("Delete", QMessageBox::DestructiveRole); confirm->setObjectName("filesDeleteConfirm");
    connect(confirm, &QPushButton::clicked, this, [this, files, folder = path_] {
        for (const auto& file : files) { RemoteFileRequest request{RemoteFileRequest::Action::Delete, joined(folder, file.name)}; request.folder = file.folder && !file.link; operate(request, {{}, true}); }
    });
    present(question, "filesDeleteDialog");
}
void FileBrowser::changeMode() {
    const auto files = selected(); if (files.isEmpty()) return;
    auto* dialog = new QDialog(this); dialog->setWindowTitle("Permissions"); auto* layout = new QVBoxLayout(dialog); auto* grid = new QGridLayout; layout->addLayout(grid);
    auto* octal = new QLineEdit(dialog); octal->setObjectName("filesMode"); octal->setAccessibleName("Permissions as an octal number"); octal->setValidator(new QRegularExpressionValidator(QRegularExpression("[0-7]{3,4}"), octal));
    const auto boxes = std::make_shared<QList<QCheckBox*>>(); const QStringList who{"Owner", "Group", "Others"}, what{"Read", "Write", "Execute"};
    for (int row = 0; row < 3; ++row) {
        grid->addWidget(new QLabel(who.at(row), dialog), row, 0);
        for (int column = 0; column < 3; ++column) { auto* box = new QCheckBox(what.at(column), dialog); box->setAccessibleName(who.at(row) + " " + what.at(column).toLower()); grid->addWidget(box, row, column + 1); boxes->append(box); }
    }
    const auto fill = [boxes](quint32 mode) { for (int i = 0; i < 9; ++i) { const QSignalBlocker blocker(boxes->at(i)); boxes->at(i)->setChecked(mode >> (8 - i) & 1); } };
    for (int i = 0; i < 9; ++i) connect(boxes->at(i), &QCheckBox::toggled, octal, [octal, i](bool on) {
        const auto bit = 1u << (8 - i), mode = octal->text().toUInt(nullptr, 8); octal->setText(QString("%1").arg(on ? mode | bit : mode & ~bit, 3, 8, QChar('0')));
    });
    connect(octal, &QLineEdit::textEdited, dialog, [fill](const QString& text) { fill(text.toUInt(nullptr, 8)); });
    octal->setText(QString("%1").arg(files.front().mode, 3, 8, QChar('0'))); fill(files.front().mode); grid->addWidget(new QLabel("Octal", dialog), 3, 0); grid->addWidget(octal, 3, 1, 1, 3);
    auto* buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel, dialog); layout->addWidget(buttons);
    connect(octal, &QLineEdit::textChanged, buttons, [octal, buttons] { buttons->button(QDialogButtonBox::Ok)->setEnabled(octal->hasAcceptableInput()); });
    connect(buttons, &QDialogButtonBox::accepted, dialog, &QDialog::accept); connect(buttons, &QDialogButtonBox::rejected, dialog, &QDialog::reject);
    connect(dialog, &QDialog::accepted, this, [this, files, octal, folder = path_] {
        for (const auto& file : files) { RemoteFileRequest request{RemoteFileRequest::Action::SetMode, joined(folder, file.name)}; request.mode = octal->text().toUInt(nullptr, 8); operate(request, {}); }
    });
    present(dialog, "filesModeDialog");
}

// Transfers -----------------------------------------------------------------------------------

void FileBrowser::chooseUpload(bool folder) {
    auto* picker = new QFileDialog(this, folder ? "Upload Folder" : "Upload Files"); picker->setFileMode(folder ? QFileDialog::Directory : QFileDialog::ExistingFiles); if (folder) picker->setOption(QFileDialog::ShowDirsOnly);
    connect(picker, &QFileDialog::filesSelected, this, [this, target = path_](const QStringList& paths) { upload(paths, target); });
    present(picker, "filesUploadPicker");
}
void FileBrowser::upload(const QStringList& localPaths, const QString& folder) {
    if (!backend_.request || path_.isEmpty()) return;
    const auto target = folder.isEmpty() ? path_ : folder; QList<QPair<QString, QString>> files; QStringList existing;
    for (const auto& path : localPaths) {
        const auto name = QFileInfo(QDir::cleanPath(path)).fileName(); if (name.isEmpty()) continue;
        files << qMakePair(QDir::cleanPath(path), name); if (target == path_ && model_->row(name) >= 0) existing << name;
    }
    if (target != path_) {
        // What is in there is not known here.
        auto* question = new QMessageBox(QMessageBox::Question, "Upload", "Upload " + counted(files.size(), "item", "items") + " to \"" + plain(nameOf(target)) + "\"?", QMessageBox::Cancel, this);
        question->setTextFormat(Qt::PlainText); question->setInformativeText("Files with the same names there are replaced.");
        auto* confirm = question->addButton("Upload", QMessageBox::AcceptRole); confirm->setObjectName("filesReplace"); connect(confirm, &QPushButton::clicked, this, [this, files, target] { startUploads(files, target); });
        present(question, "filesReplaceDialog"); return;
    }
    if (existing.isEmpty()) { startUploads(files, target); return; }
    auto* question = new QMessageBox(QMessageBox::Warning, "Replace on Server", existing.size() == 1 ? "\"" + plain(existing.front()) + "\" is already on the server." : counted(existing.size(), "item is", "items are") + " already on the server:\n\n" + listed(existing), QMessageBox::Cancel, this);
    question->setTextFormat(Qt::PlainText); question->setInformativeText("Replace overwrites files with the same name. Folders are merged."); question->setDefaultButton(QMessageBox::Cancel);
    auto* replace = question->addButton("Replace", QMessageBox::DestructiveRole); replace->setObjectName("filesReplace"); connect(replace, &QPushButton::clicked, this, [this, files, target] { startUploads(files, target); });
    if (existing.size() < files.size()) {
        auto* skip = question->addButton("Skip them", QMessageBox::AcceptRole); skip->setObjectName("filesSkip");
        connect(skip, &QPushButton::clicked, this, [this, files, existing, target] { QList<QPair<QString, QString>> rest; for (const auto& file : files) if (!existing.contains(file.second)) rest << file; startUploads(rest, target); });
    }
    present(question, "filesReplaceDialog");
}
void FileBrowser::startUploads(const QList<QPair<QString, QString>>& files, const QString& folder) {
    for (const auto& [path, name] : files) {
        if (!backend_.request) return;
        RemoteFileRequest request{RemoteFileRequest::Action::Upload, path, joined(folder, name)}; request.folder = QFileInfo(path).isDir(); request.replace = true;
        if (const auto id = backend_.request(request)) addTransfer(id, true, name, folder);
    }
}
void FileBrowser::chooseDownload() {
    const auto files = selected(); if (files.isEmpty() || !download_->isEnabled()) return;
    if (files.size() == 1 && !files.front().folder) {
        auto name = backend_.localName(files.front().name); if (name.isEmpty()) name = "download";
        auto* picker = new QFileDialog(this, "Download File"); picker->setAcceptMode(QFileDialog::AcceptSave); picker->selectFile(name);
        // The picker has asked before it returns a file that exists.
        connect(picker, &QFileDialog::fileSelected, this, [this, file = files.front(), folder = path_](const QString& target) { startDownload(file, folder, target, true); });
        present(picker, "filesDownloadPicker"); return;
    }
    auto* picker = new QFileDialog(this, "Download to Folder"); picker->setFileMode(QFileDialog::Directory); picker->setOption(QFileDialog::ShowDirsOnly);
    connect(picker, &QFileDialog::fileSelected, this, [this, files, folder = path_](const QString& target) { if (folder == path_) download(files, target); });
    present(picker, "filesDownloadPicker");
}
void FileBrowser::download(const QList<RemoteFile>& files, const QString& localFolder) {
    if (!backend_.request) return;
    QList<QPair<RemoteFile, QString>> items; QStringList existing, unusable; const QDir folder(localFolder);
    for (const auto& file : files) {
        const auto name = backend_.localName(file.name); if (name.isEmpty()) { unusable << file.name; continue; }
        items << qMakePair(file, folder.filePath(name)); if (const QFileInfo local(folder.filePath(name)); local.exists() || local.isSymLink()) existing << name;
    }
    if (!unusable.isEmpty()) say("This computer cannot use these names: " + listed(unusable).replace('\n', ", "), true);
    // Two names from the server can become the same one here. The second is then refused.
    const auto start = [this, items, existing, source = path_](bool replace) {
        for (const auto& [file, target] : items) if (const bool there = existing.contains(QFileInfo(target).fileName()); replace || !there) startDownload(file, source, target, there);
    };
    if (existing.isEmpty()) { start(false); return; }
    auto* question = new QMessageBox(QMessageBox::Warning, "Replace Files", existing.size() == 1 ? "\"" + plain(existing.front()) + "\" already exists in " + folder.path() + "." : counted(existing.size(), "item", "items") + " already exist in " + folder.path() + ":\n\n" + listed(existing), QMessageBox::Cancel, this);
    question->setTextFormat(Qt::PlainText); question->setInformativeText("Replace overwrites files with the same name. Folders are merged."); question->setDefaultButton(QMessageBox::Cancel);
    auto* replace = question->addButton("Replace", QMessageBox::DestructiveRole); replace->setObjectName("filesReplace"); connect(replace, &QPushButton::clicked, this, [start] { start(true); });
    if (existing.size() < items.size()) { auto* skip = question->addButton("Skip them", QMessageBox::AcceptRole); skip->setObjectName("filesSkip"); connect(skip, &QPushButton::clicked, this, [start] { start(false); }); }
    present(question, "filesReplaceDialog");
}
void FileBrowser::startDownload(const RemoteFile& file, const QString& folder, const QString& target, bool replace) {
    if (!backend_.request) return;
    RemoteFileRequest request{RemoteFileRequest::Action::Download, joined(folder, file.name), QDir::cleanPath(target)}; request.folder = file.folder; request.replace = replace; request.size = file.size; request.modified = file.modified;
    if (const auto id = backend_.request(request)) addTransfer(id, false, file.name, QFileInfo(target).path());
}
void FileBrowser::addTransfer(quint64 id, bool upload, const QString& name, const QString& folder) {
    auto* item = new QTreeWidgetItem(list_, {plain(name), upload ? plain(folder) : QDir::toNativeSeparators(folder), "Waiting"}); item->setIcon(0, ModernTheme::icon(upload ? "upload" : "download"));
    item->setToolTip(0, upload ? "Upload" : "Download"); item->setData(0, Qt::UserRole, id); transfers_.insert(id, {item, upload, folder, name}); updateActions();
}
void FileBrowser::endTransfer(quint64 id, const QString& status, bool problem) {
    const auto transfer = transfers_.take(id); if (!transfer.item) return;
    transfer.item->setData(0, Qt::UserRole, 0); transfer.item->setText(2, status); transfer.item->setToolTip(2, status.toHtmlEscaped());
    if (problem) transfer.item->setIcon(2, style()->standardIcon(QStyle::SP_MessageBoxWarning)); updateActions();
}
void FileBrowser::cancelTransfers(bool all) {
    QList<quint64> ids; for (const auto* item : list_->selectedItems()) if (const auto id = item->data(0, Qt::UserRole).toULongLong()) ids << id;
    // Waiting ones first, so that none of them starts in between.
    if (all || ids.isEmpty()) ids = transfers_.keys();
    std::sort(ids.begin(), ids.end(), std::greater<>()); if (backend_.cancel) for (const auto id : ids) backend_.cancel(id);
}
#include "FileBrowser.moc"
