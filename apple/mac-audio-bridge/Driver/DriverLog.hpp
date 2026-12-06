// The driver's log in the unified system log: subsystem
// dev.audiosuite.driver, so "Export logs" in Audio Suite (`log show`) and
// Console find it.
//
// libASPL traces every HAL operation. Its default tracer writes all of
// them to syslog; this one writes them at debug level, which the system
// keeps only while someone collects (`log stream --level debug`, a
// sysdiagnose), so tracing costs next to nothing. Starting and stopping
// I/O and failed changes go at info level, which is kept.

#pragma once

#include <aspl/Tracer.hpp>

#include <CoreAudio/AudioServerPlugIn.h>
#include <os/log.h>

#include <cstring>

namespace mab {

inline os_log_t DriverLog()
{
    static os_log_t log = os_log_create("dev.audiosuite.driver", "driver");
    return log;
}

inline os_log_t HalLog()
{
    static os_log_t log = os_log_create("dev.audiosuite.driver", "hal");
    return log;
}

class OsLogTracer final : public aspl::Tracer
{
public:
    OsLogTracer()
        : aspl::Tracer(aspl::Tracer::Mode::Custom, aspl::Tracer::Style::Flat)
    {
    }

    void OperationBegin(const Operation& operation) override
    {
        if (IsStartOrStop(operation)) {
            os_log_info(DriverLog(), "%{public}s by pid %d", operation.Name, operation.ClientPID);
        }
        aspl::Tracer::OperationBegin(operation);
    }

    void OperationEnd(const Operation& operation, OSStatus status) override
    {
        // A read of a property an object lacks fails all the time: only
        // failed changes are worth keeping.
        if (status != kAudioHardwareNoError && !(operation.Flags & Flags::Readonly)) {
            os_log_info(DriverLog(), "%{public}s failed with status %d", operation.Name, static_cast<int>(status));
        }
        aspl::Tracer::OperationEnd(operation, status);
    }

protected:
    void Print(const char* message) override
    {
        os_log_debug(HalLog(), "%{public}s", message);
    }

private:
    static bool IsStartOrStop(const Operation& operation)
    {
        return operation.Name != nullptr
            && (std::strcmp(operation.Name, "Device::StartIO()") == 0
                || std::strcmp(operation.Name, "Device::StopIO()") == 0);
    }
};

} // namespace mab
