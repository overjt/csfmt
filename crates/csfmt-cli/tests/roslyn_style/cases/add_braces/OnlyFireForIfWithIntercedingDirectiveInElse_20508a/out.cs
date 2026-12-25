#define test
class Program
{
    static void Main()
    {
        if (true)
        {
            return;
        }
        else
#if test
            return;
#endif
    }
}