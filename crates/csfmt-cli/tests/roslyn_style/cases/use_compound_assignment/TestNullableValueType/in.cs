class Program
{
    void Goo()
    {
        int? a = null;
        var x = a ?? (a = 1);
    }
}