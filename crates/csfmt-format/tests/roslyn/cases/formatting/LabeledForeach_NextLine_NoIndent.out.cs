class C
{
    void M()
    {
        outer:
        foreach (var x in new[] { 1 })
        {
            System.Console.Write(x);
        }
    }
}