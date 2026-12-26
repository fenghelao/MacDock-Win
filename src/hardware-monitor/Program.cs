using System.Text.Json;
using LibreHardwareMonitor.Hardware;

var computer = new Computer
{
    IsMotherboardEnabled = true,
    IsCpuEnabled = true,
};
var jsonOptions = new JsonSerializerOptions(JsonSerializerDefaults.Web);

try
{
    if (args is ["--control", var controlId, var fanId, var temperatureId])
    {
        FanDevice.Run(computer, controlId, fanId, temperatureId, null, jsonOptions);
        return 0;
    }
    if (args is ["--control", var checkedControlId, var checkedFanId, var checkedTemperatureId, var temperatureName])
    {
        FanDevice.Run(computer, checkedControlId, checkedFanId, checkedTemperatureId, temperatureName, jsonOptions);
        return 0;
    }
    if (args.Length != 0)
        throw new ArgumentException("Usage: MacDock.HardwareMonitor [--control <control-id> <fan-id> <temperature-id> [temperature-name]]");

    computer.Open();
    var readings = computer.Hardware.SelectMany(ReadSensors).ToArray();
    Console.WriteLine(JsonSerializer.Serialize(readings, jsonOptions));
    return 0;
}
catch (Exception error)
{
    Console.Error.WriteLine(error.Message);
    return 1;
}
finally
{
    computer.Close();
}

static IEnumerable<SensorReading> ReadSensors(IHardware hardware)
{
    hardware.Update();
    foreach (var sensor in hardware.Sensors)
    {
        if (sensor.SensorType is not (SensorType.Fan or SensorType.Temperature or SensorType.Control))
            continue;

        var value = sensor.Value;
        yield return new SensorReading(
            sensor.Identifier.ToString(),
            sensor.Name,
            hardware.Name,
            sensor.SensorType.ToString(),
            value is { } reading && float.IsFinite(reading) ? reading : null);
    }

    foreach (var child in hardware.SubHardware)
    {
        foreach (var reading in ReadSensors(child))
            yield return reading;
    }
}

internal sealed record SensorReading(string Id, string Name, string Hardware, string Type, float? Value);
