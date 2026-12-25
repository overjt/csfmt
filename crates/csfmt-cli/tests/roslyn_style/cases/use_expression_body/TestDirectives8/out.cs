#define DEBUG
using System;

class Program
{
    void Method()
    {
        Console.WriteLine(0);
#if DEBUG
#endif
    }
}