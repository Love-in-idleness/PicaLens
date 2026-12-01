// SPDX-License-Identifier: GPL-2.0-or-later
#include "gpu_presentation.h"

#include "core/rendertarget.h"
#include "core/renderviewport.h"
#include "effect/effecthandler.h"
#include "effect/effectwindow.h"
#include "opengl/glframebuffer.h"
#include "opengl/gltexture.h"
#include "scene/surfaceitem.h"
#include "scene/windowitem.h"

#include <QFile>
#include <QFileInfo>
#include <QElapsedTimer>
#include <QLibrary>
#include <QProcess>
#include <QRegion>
#include <QStandardPaths>
#include <QTemporaryFile>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <vector>

namespace PicaLens
{
namespace
{

constexpr auto Vertex = R"(
void main() {
    vec2 corner = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}
)";
constexpr auto Fragment = R"(
uniform sampler2D inputImage;
uniform vec2 outputSize;
out vec4 outputColor;
)";
constexpr auto Present = R"(
uniform vec2 origin;
uniform mat2 inverseAxes;
void main() {
    vec2 uv = inverseAxes * (gl_FragCoord.xy - origin);
    outputColor = texture(inputImage, vec2(uv.x, 1.0 - uv.y));
}
)";

QByteArray shaderSource(const char *name)
{
    QFile file(QByteArray(":/picalens/shaders/") + name);
    return file.open(QIODevice::ReadOnly) ? file.readAll() : QByteArray();
}

GLuint compile(GLenum kind, const QByteArray &source)
{
    const GLuint shader = glCreateShader(kind);
    const char *text = source.constData();
    glShaderSource(shader, 1, &text, nullptr);
    glCompileShader(shader);
    GLint success;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &success);
    if (success) {
        return shader;
    }
    std::array<GLchar, 2048> log{};
    glGetShaderInfoLog(shader, log.size(), nullptr, log.data());
    qWarning("picalens shader compilation failed: %s", log.data());
    glDeleteShader(shader);
    return 0;
}

GLuint link(const QByteArray &version, const QByteArray &fragment)
{
    const GLuint vs = compile(GL_VERTEX_SHADER, version + Vertex);
    const GLuint fs = compile(GL_FRAGMENT_SHADER, version + Fragment + fragment);
    GLuint program = 0;
    if (vs && fs) {
        program = glCreateProgram();
        glAttachShader(program, vs);
        glAttachShader(program, fs);
        glLinkProgram(program);
        GLint success;
        glGetProgramiv(program, GL_LINK_STATUS, &success);
        if (!success) {
            std::array<GLchar, 2048> log{};
            glGetProgramInfoLog(program, log.size(), nullptr, log.data());
            qWarning("picalens shader linking failed: %s", log.data());
            glDeleteProgram(program);
            program = 0;
        }
    }
    glDeleteShader(vs);
    glDeleteShader(fs);
    return program;
}

struct Program {
    Program() = default;
    Program(const Program &) = delete;
    Program &operator=(const Program &) = delete;
    ~Program() { glDeleteProgram(id); }

    void load(const QByteArray &version, const QByteArray &fragment)
    {
        id = link(version, fragment);
        if (id) {
            sampler = glGetUniformLocation(id, "inputImage");
            size = glGetUniformLocation(id, "outputSize");
            sharpness = glGetUniformLocation(id, "sharpness");
        }
    }

    void use(GLuint texture, const QSize &extent, float sharp = 0.8f) const
    {
        glUseProgram(id);
        glBindTexture(GL_TEXTURE_2D, texture);
        glUniform1i(sampler, 0);
        glUniform2f(size, extent.width(), extent.height());
        if (sharpness >= 0) {
            glUniform1f(sharpness, sharp);
        }
    }

    GLuint id = 0;
    GLint sampler = -1;
    GLint size = -1;
    GLint sharpness = -1;
};

struct Target {
    std::unique_ptr<KWin::GLTexture> texture;
    std::unique_ptr<KWin::GLFramebuffer> framebuffer;

    bool allocate(const QSize &size)
    {
        if (framebuffer && framebuffer->size() == size) {
            return true;
        }
        auto image = KWin::GLTexture::allocate(GL_RGBA8, size);
        if (!image) {
            return false;
        }
        image->setWrapMode(GL_CLAMP_TO_EDGE);
        image->setFilter(GL_LINEAR);
        auto fbo = std::make_unique<KWin::GLFramebuffer>(image.get());
        if (!fbo->valid()) {
            return false;
        }
        framebuffer = std::move(fbo);
        texture = std::move(image);
        return true;
    }

    GLuint id() const { return texture->texture(); }
};

// KWin tracks its own FBO stack. The native passes use it and restore the GL
// state that the scene still needs after this fullscreen effect.
class FramebufferBinding
{
public:
    explicit FramebufferBinding(KWin::GLFramebuffer *framebuffer)
    {
        KWin::GLFramebuffer::pushFramebuffer(framebuffer);
    }
    ~FramebufferBinding() { KWin::GLFramebuffer::popFramebuffer(); }
};

class DrawState
{
public:
    DrawState()
    {
        glGetIntegerv(GL_VIEWPORT, viewport.data());
        glGetIntegerv(GL_SCISSOR_BOX, scissor.data());
        glGetIntegerv(GL_CURRENT_PROGRAM, &program);
        glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &vao);
        glGetIntegerv(GL_ACTIVE_TEXTURE, &activeTexture);
        glActiveTexture(GL_TEXTURE0);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &texture);
        glGetIntegerv(GL_SAMPLER_BINDING, &sampler);
        glGetBooleanv(GL_COLOR_WRITEMASK, colorMask.data());
        glGetFloatv(GL_COLOR_CLEAR_VALUE, clearColor.data());
        glBindSampler(0, 0);
    }

    ~DrawState()
    {
        glUseProgram(program);
        glBindVertexArray(vao);
        glActiveTexture(GL_TEXTURE0);
        glBindTexture(GL_TEXTURE_2D, texture);
        glBindSampler(0, sampler);
        glActiveTexture(activeTexture);
        glViewport(viewport[0], viewport[1], viewport[2], viewport[3]);
        glScissor(scissor[0], scissor[1], scissor[2], scissor[3]);
        glColorMask(colorMask[0], colorMask[1], colorMask[2], colorMask[3]);
        glClearColor(clearColor[0], clearColor[1], clearColor[2], clearColor[3]);
        for (const auto &entry : capabilities) {
            entry.enabled ? glEnable(entry.state) : glDisable(entry.state);
        }
    }

    void prepare() const
    {
        glActiveTexture(GL_TEXTURE0);
        glBindSampler(0, 0);
        for (const auto &entry : capabilities) {
            glDisable(entry.state);
        }
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        glClearColor(0, 0, 0, 1);
    }

private:
    struct Capability {
        GLenum state;
        bool enabled;
    };
    std::array<Capability, 5> capabilities{{
        {GL_BLEND, bool(glIsEnabled(GL_BLEND))},
        {GL_SCISSOR_TEST, bool(glIsEnabled(GL_SCISSOR_TEST))},
        {GL_CULL_FACE, bool(glIsEnabled(GL_CULL_FACE))},
        {GL_DEPTH_TEST, bool(glIsEnabled(GL_DEPTH_TEST))},
        {GL_STENCIL_TEST, bool(glIsEnabled(GL_STENCIL_TEST))},
    }};
    std::array<GLint, 4> viewport{}, scissor{};
    std::array<GLboolean, 4> colorMask{};
    std::array<GLfloat, 4> clearColor{};
    GLint program, vao, activeTexture, texture, sampler;
};

constexpr qsizetype MaxPixels = 3840 * 2160;
constexpr qsizetype FrameBytes = MaxPixels * 4;
constexpr auto WorkerPath = "/usr/lib/picalens/picalens-render";

bool fits(const QSize &size)
{
    return !size.isEmpty() && size.width() <= 8192 && size.height() <= 8192
        && qsizetype(size.width()) * size.height() <= MaxPixels;
}

QSize extent(const QSize &source, const QSize &destination, int maxTexture, bool anime)
{
    if (source.isEmpty() || destination.isEmpty()) {
        return {};
    }
    const double w = destination.width();
    const double h = destination.height();
    double scale = std::min({1., std::sqrt(double(MaxPixels) / (w * h)),
                            double(maxTexture) / std::max(w, h)});
    if (!anime) {
        scale = std::min({scale, 2. * source.width() / w, 2. * source.height() / h});
    }
    const QSize size(std::max(1, int(std::floor(w * scale))), std::max(1, int(std::floor(h * scale))));
    if (!anime && (size.width() < source.width() || size.height() < source.height() || size == source)) {
        return {};
    }
    return size;
}

QString compositorRenderNode()
{
    QLibrary egl(QStringLiteral("EGL"), 1);
    using Current = void *(*)();
    using GetProc = QFunctionPointer (*)(const char *);
    using QueryDisplay = unsigned int (*)(void *, int, intptr_t *);
    using QueryDevice = const char *(*)(void *, int);
    const auto display = reinterpret_cast<Current>(egl.resolve("eglGetCurrentDisplay"));
    const auto proc = reinterpret_cast<GetProc>(egl.resolve("eglGetProcAddress"));
    if (!display || !proc || !display()) {
        return {};
    }
    const auto queryDisplay = reinterpret_cast<QueryDisplay>(proc("eglQueryDisplayAttribEXT"));
    const auto queryDevice = reinterpret_cast<QueryDevice>(proc("eglQueryDeviceStringEXT"));
    intptr_t device = 0;
    if (queryDisplay && queryDevice && queryDisplay(display(), 0x322c, &device) && device) {
        // EGL_DEVICE_EXT and EGL_DRM_RENDER_NODE_FILE_EXT.
        return QString::fromUtf8(queryDevice(reinterpret_cast<void *>(device), 0x3377));
    }
    return {};
}

class PixelBufferBinding
{
public:
    PixelBufferBinding(bool pack, GLuint buffer)
        : target(pack ? GL_PIXEL_PACK_BUFFER : GL_PIXEL_UNPACK_BUFFER)
        , entries(pack ? std::array<GLenum, 4>{GL_PACK_ALIGNMENT, GL_PACK_ROW_LENGTH, GL_PACK_SKIP_PIXELS, GL_PACK_SKIP_ROWS}
                       : std::array<GLenum, 4>{GL_UNPACK_ALIGNMENT, GL_UNPACK_ROW_LENGTH, GL_UNPACK_SKIP_PIXELS, GL_UNPACK_SKIP_ROWS})
    {
        glGetIntegerv(pack ? GL_PIXEL_PACK_BUFFER_BINDING : GL_PIXEL_UNPACK_BUFFER_BINDING, &previous);
        glBindBuffer(target, buffer);
        for (size_t index = 0; index < entries.size(); ++index) {
            glGetIntegerv(entries[index], &values[index]);
            glPixelStorei(entries[index], index == 0 ? 4 : 0);
        }
    }

    ~PixelBufferBinding()
    {
        for (size_t index = 0; index < entries.size(); ++index) {
            glPixelStorei(entries[index], values[index]);
        }
        glBindBuffer(target, previous);
    }

private:
    const GLenum target;
    const std::array<GLenum, 4> entries;
    std::array<GLint, 4> values{};
    GLint previous = 0;
};

QString workerFilterName(Filter filter)
{
    switch (filter) {
    case Filter::Fsr: return QStringLiteral("fsr");
    case Filter::Sgsr: return QStringLiteral("sgsr");
    case Filter::Cas: return QStringLiteral("cas");
    case Filter::SharpBilinear: return QStringLiteral("sharp-bilinear");
    case Filter::Xbrz: return QStringLiteral("xbrz");
    case Filter::Crt: return QStringLiteral("crt");
    case Filter::Anime4k: return QStringLiteral("anime4k");
    case Filter::Linear: return QStringLiteral("linear");
    }
    return QStringLiteral("linear");
}

class RenderWorker
{
public:
    RenderWorker(QString device, int sharpness, bool postSharpen, bool postDeband, std::function<void()> repaint)
        : m_device(std::move(device))
        , m_sharpness(std::clamp(sharpness, 0, 100))
        , m_postSharpen(postSharpen)
        , m_postDeband(postDeband)
        , m_repaint(std::move(repaint)) {}

    ~RenderWorker()
    {
        if (m_process) {
            auto *process = m_process.release();
            QObject::disconnect(process, nullptr, nullptr, nullptr);
            if (process->state() != QProcess::NotRunning) {
                QObject::connect(process, &QProcess::finished, process, &QObject::deleteLater);
                process->kill();
            } else {
                delete process;
            }
        }
        if (m_fence) {
            glDeleteSync(m_fence);
        }
        if (m_buffer) {
            glDeleteBuffers(1, &m_buffer);
        }
        if (m_upload) {
            glDeleteBuffers(1, &m_upload);
        }
    }

    bool update(const QSize &source, const QSize &output, Filter filter, GLuint outputTexture)
    {
        if (!m_process) {
            m_sourceSize = source;
            m_outputSize = output;
            if (!start(filter)) {
                return false;
            }
        } else if (source != m_sourceSize || output != m_outputSize) {
            // A pending buffer belongs to the geometry at the time it was read.
            m_error = "render_size";
            return false;
        }
        while (m_process->canReadLine()) {
            const QByteArray line = m_process->readLine().trimmed();
            if (line == "ready" && !m_ready) {
                m_ready = true;
            } else if (line == "frame" && m_inFlight) {
                if (!upload(output, outputTexture)) {
                    return false;
                }
                m_inFlight = false;
                m_hasFrame = true;
            } else {
                if (line == "error render_gpu_missing") m_error = "render_gpu_missing";
                if (line == "error render_gpu_driver") m_error = "render_gpu_driver";
                if (line == "error render_size") m_error = "render_size";
                return false;
            }
        }
        if (m_process->state() == QProcess::NotRunning || (pending() && m_deadline.hasExpired(10000))) {
            return false;
        }
        if (!m_ready || m_inFlight || !m_fence) {
            return true;
        }
        const auto status = glClientWaitSync(m_fence, GL_SYNC_FLUSH_COMMANDS_BIT, 0);
        if (status == GL_TIMEOUT_EXPIRED) {
            return true;
        }
        if (status == GL_WAIT_FAILED) {
            return false;
        }
        glDeleteSync(m_fence);
        m_fence = nullptr;
        const PixelBufferBinding binding(true, m_buffer);
        auto *bytes = glMapBufferRange(GL_PIXEL_PACK_BUFFER, 0, m_sourceBytes, GL_MAP_READ_BIT);
        if (!bytes) {
            return false;
        }
        std::memcpy(m_shared, bytes, m_sourceBytes);
        if (!glUnmapBuffer(GL_PIXEL_PACK_BUFFER)) {
            return false;
        }
        const auto request = QByteArray::number(source.width()) + ' ' + QByteArray::number(source.height())
            + ' ' + QByteArray::number(output.width()) + ' ' + QByteArray::number(output.height()) + '\n';
        if (m_process->write(request) != request.size()) {
            return false;
        }
        m_inFlight = true;
        m_deadline.restart();
        return true;
    }

    bool capture(const QSize &source)
    {
        if (!m_buffer) {
            glGenBuffers(1, &m_buffer);
            if (!m_buffer) {
                return false;
            }
        }
        const PixelBufferBinding binding(true, m_buffer);
        const qsizetype bytes = qsizetype(source.width()) * source.height() * 4;
        if (bytes != m_sourceBytes) {
            m_sourceBytes = bytes;
            glBufferData(GL_PIXEL_PACK_BUFFER, bytes, nullptr, GL_STREAM_READ);
        }
        glReadPixels(0, 0, source.width(), source.height(), GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
        m_fence = glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
        if (!m_inFlight) {
            m_deadline.restart();
        }
        dirty = false;
        return m_fence != nullptr;
    }

    bool canCapture() const { return dirty && m_ready && !m_fence; }
    bool pending() const { return !m_ready || m_inFlight || m_fence; }
    bool hasFrame() const { return m_hasFrame; }
    const char *error() const { return m_error; }
    bool dirty = true;

private:
    bool upload(const QSize &output, GLuint texture)
    {
        if (!m_upload) {
            glGenBuffers(1, &m_upload);
            if (!m_upload) {
                return false;
            }
        }
        const PixelBufferBinding binding(false, m_upload);
        const qsizetype bytes = qsizetype(output.width()) * output.height() * 4;
        glBufferData(GL_PIXEL_UNPACK_BUFFER, bytes, nullptr, GL_STREAM_DRAW);
        auto *staging = glMapBufferRange(GL_PIXEL_UNPACK_BUFFER, 0, bytes,
                                        GL_MAP_WRITE_BIT | GL_MAP_INVALIDATE_BUFFER_BIT);
        if (!staging) {
            return false;
        }
        std::memcpy(staging, m_shared + FrameBytes, bytes);
        if (!glUnmapBuffer(GL_PIXEL_UNPACK_BUFFER)) {
            return false;
        }
        glBindTexture(GL_TEXTURE_2D, texture);
        glTexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, output.width(), output.height(),
                        GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
        return true;
    }

    bool start(Filter filter)
    {
        const QString runtime = QStandardPaths::writableLocation(QStandardPaths::RuntimeLocation);
        if (runtime.isEmpty() || !GpuPresentation::workerAvailable()) {
            return false;
        }
        m_file.setFileTemplate(runtime + QStringLiteral("/picalens-XXXXXX.rgba"));
        if (!m_file.open() || !m_file.resize(2 * FrameBytes)) {
            return false;
        }
        m_shared = m_file.map(0, 2 * FrameBytes);
        if (!m_shared) {
            return false;
        }
        const auto name = workerFilterName(filter);
        m_process = std::make_unique<QProcess>();
        m_process->setProcessChannelMode(QProcess::ForwardedErrorChannel);
        QObject::connect(m_process.get(), &QProcess::readyReadStandardOutput, m_process.get(), m_repaint);
        QObject::connect(m_process.get(), &QProcess::stateChanged, m_process.get(), m_repaint);
        const QString hint = m_device.isEmpty() ? compositorRenderNode() : QString();
        m_deadline.start();
        m_process->start(QString::fromLatin1(WorkerPath),
                         {QStringLiteral("--run"), name, m_device, hint, m_file.fileName(),
                          QStringLiteral("flip"), QString::number(m_sharpness),
                          m_postSharpen ? QStringLiteral("1") : QStringLiteral("0"),
                          m_postDeband ? QStringLiteral("1") : QStringLiteral("0")});
        return true;
    }

    QString m_device;
    int m_sharpness = 80;
    bool m_postSharpen = false;
    bool m_postDeband = false;
    std::function<void()> m_repaint;
    QTemporaryFile m_file;
    uchar *m_shared = nullptr;
    std::unique_ptr<QProcess> m_process;
    QElapsedTimer m_deadline;
    QSize m_sourceSize, m_outputSize;
    GLuint m_buffer = 0;
    GLuint m_upload = 0;
    GLsync m_fence = nullptr;
    qsizetype m_sourceBytes = 0;
    bool m_ready = false;
    bool m_inFlight = false;
    bool m_hasFrame = false;
    const char *m_error = "render_worker_failed";
};

QPointF glPoint(const KWin::RenderViewport &viewport, const KWin::RenderTarget &target, QPointF logical)
{
    const auto point = viewport.mapToRenderTarget(logical);
    return QPointF(point.x(), target.size().height() - point.y());
}

}

struct GpuPresentation::Pipeline {
    Pipeline(Filter filter, const QString &device, int sharpness, bool postSharpen,
             bool postDeband, std::function<void()> repaint)
        : filter(filter)
        , sharpness(std::clamp(sharpness, 0, 100) / 100.0f)
        , postSharpen(postSharpen && filter != Filter::Cas)
        , postDeband(postDeband)
    {
        const bool needsWorker = filter == Filter::Xbrz || filter == Filter::Anime4k
            || !device.isEmpty();
        if (needsWorker) {
            worker = std::make_unique<RenderWorker>(device, sharpness, postSharpen, postDeband,
                                                    std::move(repaint));
        }
    }
    ~Pipeline() { if (vao) glDeleteVertexArrays(1, &vao); }

    std::vector<const Program *> activePasses() const
    {
        std::vector<const Program *> passes;
        passes.reserve(4);
        passes.push_back(&upscale);
        if (filter == Filter::Fsr) {
            passes.push_back(&sharpen);
        }
        if (postSharpen) {
            passes.push_back(&postCas);
        }
        if (postDeband) {
            passes.push_back(&postDebandProgram);
        }
        return passes;
    }

    bool nativeReady() const
    {
        for (const Program *pass : activePasses()) {
            if (!pass->id) {
                return false;
            }
        }
        return true;
    }

    bool initialize()
    {
        if (vao) {
            return present.id && (worker || nativeReady());
        }
        const bool desktop = epoxy_is_desktop_gl();
        if (epoxy_gl_version() < (desktop ? 40 : 31)) {
            return false;
        }
        const QByteArray version = desktop ? "#version 400 core\n"
                                           : "#version 310 es\nprecision highp float;\nprecision highp int;\n";
        if (!worker) {
            switch (filter) {
            case Filter::Fsr: {
                const auto fsr = shaderSource("fsr1.glsl");
                upscale.load(version, "#define FSR_EASU_F\n" + fsr + shaderSource("easu-pass.glsl"));
                sharpen.load(version, "#define FSR_RCAS_F\n" + fsr + shaderSource("rcas-pass.glsl"));
                break;
            }
            case Filter::Sgsr:
                upscale.load(version, shaderSource("sgsr1.glsl") + shaderSource("sgsr-pass.glsl"));
                break;
            case Filter::Cas:
                upscale.load(version, shaderSource("cas.glsl"));
                break;
            case Filter::SharpBilinear:
                upscale.load(version, shaderSource("sharp-bilinear.glsl"));
                break;
            case Filter::Crt:
                upscale.load(version, shaderSource("crt.glsl"));
                break;
            default:
                break;
            }
            if (postSharpen) {
                postCas.load(version, shaderSource("cas.glsl"));
            }
            if (postDeband) {
                postDebandProgram.load(version, shaderSource("deband.glsl"));
            }
        }
        present.load(version, Present);
        glGenVertexArrays(1, &vao);
        glGetIntegerv(GL_MAX_TEXTURE_SIZE, &maxTexture);
        return vao && present.id && (worker || nativeReady());
    }

    void drawPass(const Program &program, GLuint input, const Target &destination, const QSize &size)
    {
        FramebufferBinding binding(destination.framebuffer.get());
        glViewport(0, 0, size.width(), size.height());
        program.use(input, size, sharpness);
        glDrawArrays(GL_TRIANGLES, 0, 3);
    }

    Filter filter;
    float sharpness = 0.8f;
    bool postSharpen = false;
    bool postDeband = false;
    std::unique_ptr<RenderWorker> worker;
    Program upscale, sharpen, postCas, postDebandProgram, present;
    Target source, intermediate, output;
    GLuint vao = 0;
    GLint maxTexture = 0;
    const char *error = "interactive_filter_unavailable";
};

GpuPresentation::GpuPresentation(Filter filter, const QString &device, int sharpness,
                                 bool postSharpen, bool postDeband, std::function<void()> repaint)
    : m_pipeline(std::make_unique<Pipeline>(filter, device, sharpness, postSharpen, postDeband,
                                            std::move(repaint))) {}
GpuPresentation::~GpuPresentation() = default;

bool GpuPresentation::workerAvailable()
{
    return QFileInfo(QString::fromLatin1(WorkerPath)).isExecutable();
}

void GpuPresentation::sourceDamaged()
{
    if (m_pipeline->worker) {
        m_pipeline->worker->dirty = true;
    }
}

bool GpuPresentation::pending() const
{
    return m_pipeline->worker && m_pipeline->worker->pending();
}

bool GpuPresentation::hasFrame() const
{
    return !m_pipeline->worker || m_pipeline->worker->hasFrame();
}

const char *GpuPresentation::error() const
{
    return m_pipeline->error;
}

bool GpuPresentation::paint(KWin::EffectWindow *window, const Presentation &presentation,
                            const KWin::RenderTarget &target, const KWin::RenderViewport &viewport,
                            const Damage &damage)
{
    const auto *item = window ? window->windowItem() : nullptr;
    const auto *surface = item ? item->surfaceItem() : nullptr;
    if (!surface || !surface->isVisible() || !target.framebuffer()) {
        return false;
    }
#ifdef PICALENS_KWIN_67
    if (!surface->buffer() || !surface->texture()) {
        return false;
    }
#else
    const auto *pixmap = surface->pixmap();
    if (!pixmap || pixmap->isDiscarded() || !pixmap->texture()->isValid()) {
        return false;
    }
#endif
    const QSizeF pixels = surface->bufferSourceBox().size();
    const QSizeF logical = surface->destinationSize();
    if (pixels.isEmpty() || logical.isEmpty()) {
        return false;
    }
    const auto sourceScale = std::min(pixels.width() / logical.width(), pixels.height() / logical.height());
    const QSize sourceSize = (presentation.source.size() * sourceScale).toSize();
    const QSize destinationSize = (QSizeF(presentation.destination.size()) * viewport.scale()).toSize();
    auto &p = *m_pipeline;
    const DrawState state;
    if (!p.initialize()) {
        return false;
    }
    const bool unrestricted = p.filter != Filter::Fsr && p.filter != Filter::Sgsr;
    const QSize processed = extent(sourceSize, destinationSize, p.worker ? std::min(8192, p.maxTexture) : p.maxTexture,
                                   unrestricted);
    if (processed.isEmpty() || (p.worker && !fits(sourceSize))) {
        p.error = p.worker ? "render_size" : "interactive_filter_unavailable";
        return false;
    }
    const auto passes = p.worker ? std::vector<const Program *>{} : p.activePasses();
    if (!p.source.allocate(sourceSize) || !p.output.allocate(processed)
        || (!p.worker && passes.size() > 1 && !p.intermediate.allocate(processed))) {
        return false;
    }
    if (p.worker && !p.worker->update(sourceSize, processed, p.filter, p.output.id())) {
        p.error = p.worker->error();
        return false;
    }

    if (!p.worker || p.worker->canCapture()) {
        const KWin::RenderTarget sourceTarget(p.source.framebuffer.get(), target.colorDescription());
#ifdef PICALENS_KWIN_67
        const KWin::RenderViewport sourceViewport(KWin::RectF(presentation.source), sourceScale, sourceTarget, QPoint());
        const Damage sourceDamage(KWin::Rect(paintRect(sourceViewport, presentation.source.toAlignedRect())));
#else
        const KWin::RenderViewport sourceViewport(presentation.source, sourceScale, sourceTarget);
        const Damage sourceDamage(paintRect(sourceViewport, presentation.source.toAlignedRect()));
#endif
        FramebufferBinding binding(p.source.framebuffer.get());
        state.prepare();
        glViewport(0, 0, sourceSize.width(), sourceSize.height());
        glClear(GL_COLOR_BUFFER_BIT);
        KWin::WindowPaintData data;
        KWin::effects->renderWindow(sourceTarget, sourceViewport, window,
            KWin::Effect::PAINT_WINDOW_TRANSFORMED | KWin::Effect::PAINT_WINDOW_TRANSLUCENT,
            sourceDamage, data);
        if (p.worker && !p.worker->capture(sourceSize)) {
            p.error = p.worker->error();
            return false;
        }
    }

    state.prepare();
    glBindVertexArray(p.vao);
    if (!p.worker) {
        bool toOutput = (passes.size() % 2 == 1);
        GLuint inputTex = p.source.id();
        for (const Program *pass : passes) {
            const Target &dst = toOutput ? p.output : p.intermediate;
            p.drawPass(*pass, inputTex, dst, processed);
            inputTex = dst.id();
            toOutput = !toOutput;
        }
    }

    const QRectF destination(presentation.destination);
    const QPointF origin = glPoint(viewport, target, destination.topLeft());
    const QPointF xAxis = glPoint(viewport, target, destination.topRight()) - origin;
    const QPointF yAxis = glPoint(viewport, target, destination.bottomLeft()) - origin;
    const double det = xAxis.x() * yAxis.y() - xAxis.y() * yAxis.x();
    if (std::abs(det) < 1.) {
        return false;
    }
    const GLfloat inverse[] = {float(yAxis.y() / det), float(-xAxis.y() / det),
                               float(-yAxis.x() / det), float(xAxis.x() / det)};

    FramebufferBinding binding(target.framebuffer());
    clearGlDamage(target, viewport, damage.intersected(paintRect(viewport, presentation.outputRect)));
    if (!hasFrame()) {
        return true;
    }
    glViewport(0, 0, target.size().width(), target.size().height());
    glEnable(GL_SCISSOR_TEST);
    p.present.use(p.output.id(), processed);
    glUniform2f(glGetUniformLocation(p.present.id, "origin"), origin.x(), origin.y());
    glUniformMatrix2fv(glGetUniformLocation(p.present.id, "inverseAxes"), 1, GL_FALSE, inverse);
    const auto visible = damage.intersected(paintRect(viewport, presentation.destination));
#ifdef PICALENS_KWIN_67
    const auto clipped = visible.intersected(target.transformedRect());
    for (const auto &rect : clipped.rects()) {
        const QRect device = viewport.transform().map(rect, target.transformedSize());
#else
    for (const QRect &rect : visible) {
        const QRect device = viewport.mapToRenderTarget(rect);
#endif
        const QRect bounded = device.intersected(QRect(QPoint(), target.size()));
        if (!bounded.isEmpty()) {
            glScissor(bounded.x(), target.size().height() - bounded.y() - bounded.height(),
                      bounded.width(), bounded.height());
            glDrawArrays(GL_TRIANGLES, 0, 3);
        }
    }
    return true;
}

}
