using System.Diagnostics;
using System.Globalization;
using System.Text.Json;
using LibreHardwareMonitor.Hardware;

internal static class FanDevice
{
    private const int WriteAttempts = 3;
    private const int ReadbackAttempts = 2;
    private const int ReadbackDelayMilliseconds = 150;
    private const float PwmTolerance = 2f;
    private static readonly TimeSpan CommandTimeout = TimeSpan.FromSeconds(15);

    public static void Run(
        Computer computer,
        string controlId,
        string fanId,
        string temperatureId,
        string? requiredTemperatureName,
        JsonSerializerOptions jsonOptions)
    {
        using var lease = new Mutex(false, @"Global\MacDock-Win.FanControl");
        if (!TryAcquire(lease))
            throw new InvalidOperationException("MacDock-Win already owns the fan controller.");

        try
        {
            computer.Open();
            var sensors = computer.Hardware.SelectMany(DiscoverSensors).ToArray();
            var output = FindSensor(sensors, controlId, SensorType.Control);
            var fan = FindSensor(sensors, fanId, SensorType.Fan);
            var temperature = FindSensor(sensors, temperatureId, SensorType.Temperature);
            if (requiredTemperatureName is not null && temperature.Name != requiredTemperatureName)
                throw new InvalidOperationException($"Expected temperature sensor {requiredTemperatureName}, found {temperature.Name}.");
            if (!ReferenceEquals(output.Hardware, fan.Hardware) || output.Index != fan.Index)
                throw new ArgumentException("The PWM output and RPM input must identify the same fan channel.");

            var control = output.Control ?? throw new InvalidOperationException("The fan channel has no PWM control.");
            if (control.MaxSoftwareValue < 100f)
                throw new InvalidOperationException("This controller does not support a 100% PWM setpoint.");

            var ownsOutput = false;
            try
            {
                while (Task.Run(Console.ReadLine).WaitAsync(CommandTimeout).GetAwaiter().GetResult() is { } command)
                {
                    switch (command)
                    {
                        case "sample":
                            break;
                        case "restore":
                            if (ownsOutput)
                            {
                                control.SetDefault();
                                ownsOutput = false;
                            }
                            break;
                        default:
                            var duty = ParseDuty(command);
                            AssertExclusiveControl();
                            temperature.Hardware.Update();
                            if (ReadValue(temperature) is not { } temp || temp >= 85f)
                                duty = 100;
                            if (duty < control.MinSoftwareValue)
                                throw new InvalidOperationException("The requested PWM is below the hardware minimum.");

                            ownsOutput = true;
                            SetDuty(control, output, duty);
                            break;
                    }

                    temperature.Hardware.Update();
                    fan.Hardware.Update();
                    var reading = new FanReading(ReadValue(temperature), ReadValue(fan), ReadValue(output));
                    Console.WriteLine(JsonSerializer.Serialize(reading, jsonOptions));
                    Console.Out.Flush();
                }
            }
            finally
            {
                if (ownsOutput)
                    control.SetDefault();
            }
        }
        finally
        {
            lease.ReleaseMutex();
        }
    }

    private static bool TryAcquire(Mutex lease)
    {
        try
        {
            return lease.WaitOne(0);
        }
        catch (AbandonedMutexException)
        {
            return true;
        }
    }

    private static IEnumerable<ISensor> DiscoverSensors(IHardware hardware)
    {
        hardware.Update();
        return hardware.Sensors.Concat(hardware.SubHardware.SelectMany(DiscoverSensors));
    }

    private static ISensor FindSensor(IEnumerable<ISensor> sensors, string id, SensorType type) =>
        sensors.SingleOrDefault(sensor => sensor.SensorType == type && sensor.Identifier.ToString() == id)
        ?? throw new InvalidOperationException($"Unable to find {type} sensor {id}.");

    private static float? ReadValue(ISensor sensor) =>
        sensor.Value is { } value && float.IsFinite(value) ? value : null;

    private static void SetDuty(IControl control, ISensor output, byte duty)
    {
        for (var write = 0; write < WriteAttempts; write++)
        {
            AssertExclusiveControl();
            if (control.ControlMode == ControlMode.Software && control.SoftwareValue == duty)
            {
                // LibreHardwareMonitor only writes when the mode or requested value changes.
                // An adjacent float retriggers the write without switching to firmware control.
                var retryValue = duty < control.MaxSoftwareValue
                    ? MathF.BitIncrement(duty)
                    : MathF.BitDecrement(duty);
                if (retryValue >= control.MinSoftwareValue && retryValue <= control.MaxSoftwareValue)
                    control.SetSoftware(retryValue);
            }
            control.SetSoftware(duty);

            // NCT6687D can skip a write or refresh while another client holds the ISA bus mutex.
            for (var read = 0; read < ReadbackAttempts; read++)
            {
                Thread.Sleep(ReadbackDelayMilliseconds);
                output.Hardware.Update();
                if (ReadValue(output) is >= 0f and <= 100f and { } measured && Math.Abs(measured - duty) <= PwmTolerance)
                    return;
            }
        }
    }

    private static byte ParseDuty(string command)
    {
        if (!command.StartsWith("set ", StringComparison.Ordinal)
            || !byte.TryParse(command.AsSpan(4), NumberStyles.None, CultureInfo.InvariantCulture, out var duty)
            || duty > 100)
            throw new ArgumentException("Expected sample, restore, or set followed by a percentage from 0 to 100.");
        return duty;
    }

    private static void AssertExclusiveControl()
    {
        if (IsProcessRunning("FanControl") || IsProcessRunning("FanControl.Service"))
            throw new InvalidOperationException("FanControl is running. Exit it before taking control of the fan.");
    }

    private static bool IsProcessRunning(string name)
    {
        var processes = Process.GetProcessesByName(name);
        foreach (var process in processes)
            process.Dispose();
        return processes.Length != 0;
    }

    private sealed record FanReading(float? TemperatureC, float? Rpm, float? DutyPercent);
}
