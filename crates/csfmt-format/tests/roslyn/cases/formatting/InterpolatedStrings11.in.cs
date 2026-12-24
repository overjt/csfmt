
class C
{
    void M()
    {
        var hostAddress = "host";
        var nasTypeId = "nas";
        var version = "1.2";
        var c = $"{      hostAddress?? ""}/{nasTypeId   }/{version??""}";
    }
}